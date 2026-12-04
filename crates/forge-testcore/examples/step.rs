//! **A program that steps a core itself,** in Rust: it opens the test core with a game, holds
//! right for two seconds, reads back what each picture says, goes back to a state, and controls
//! the game with a call. `cargo run -p forge-testcore --example step -- FOLDER` runs it; its
//! files are in FOLDER.

use std::path::PathBuf;

use forge_app::library::Library;
use forge_app::standalone::{Input, PLAYERS};
use serde_json::Map;

fn main() -> Result<(), String> {
    let folder = std::env::args_os().nth(1).map_or_else(std::env::temp_dir, PathBuf::from);
    let game = folder.join("game.test");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    std::fs::write(&game, b"any bytes are a game").map_err(|e| e.to_string())?;
    let mut library = Library::open(forge_testcore::CORE, &game, &folder.join("data"), &Map::new())
        .map_err(|e| e.text)?;
    let mut input = [Input::default(); PLAYERS];
    input[0].buttons = 1 << 3; // right
    for frame in 1..=120 {
        library.step(&input)?;
        let (size, rgba) = library.picture();
        // Each frame was shown once, with the input that it was given.
        if forge_testcore::read(size, rgba) != Some((frame, 1 << 3)) {
            return Err(format!("frame {frame} does not show itself"));
        }
    }
    let state = library.save()?;
    let shown = library.picture().1.to_vec();
    library.step(&[Input::default(); PLAYERS])?;
    library.load(&state)?;
    if library.picture().1 != shown {
        return Err("the state did not give its picture back".into());
    }
    println!(
        "{}",
        library.call(r#"{"call": "read_memory", "region": "ram", "address": 0, "length": 12}"#)
    );
    println!("{}", library.call(r#"{"call": "save_state", "slot": 1}"#));
    while let Some(event) = library.next_event() {
        println!("{event}");
    }
    println!("ok: 120 frames, a state, and two calls");
    Ok(())
}
