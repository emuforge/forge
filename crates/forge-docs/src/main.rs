//! `forge-docs check REPOSITORY` checks an emulator's documentation, which
//! is its `docs` folder, with the code that the site makes the pages with.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use forge_docs::{Book, Source};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ["check", root] = args[..] else {
        eprintln!("usage: forge-docs check REPOSITORY");
        return ExitCode::from(2);
    };
    let root = Path::new(root);
    let source = Source { base: "/", repository: "owner/name", commit: "main" };
    let mut book = match Book::load(&root.join("docs"), &source) {
        Ok(book) => book,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::FAILURE;
        }
    };
    for (file, path) in &book.outside {
        if !root.join(path).exists() {
            book.problems.push(format!("docs/{file}: there is no {path} in the repository"));
        }
    }
    let missing = book.missing();
    book.problems.extend(missing);
    if book.problems.is_empty() {
        println!("docs: {} pages, all valid", book.pages.len());
        return ExitCode::SUCCESS;
    }
    book.problems.iter().for_each(|line| eprintln!("{line}"));
    ExitCode::FAILURE
}
