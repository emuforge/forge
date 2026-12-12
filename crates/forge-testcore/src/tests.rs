//! The test core keeps to the interface, its pictures say what they show, and its C API works
//! as `emuforge.h` says.

use std::ffi::{CStr, CString};
use std::path::PathBuf;

use forge_app::library::{Library, check};
use forge_app::standalone::PLAYERS;
use serde_json::{Map, Value};

use super::*;

/// A folder of its own for each test, with a game in it.
fn folder(name: &str) -> (PathBuf, PathBuf) {
    let path = std::env::temp_dir().join(format!("forge-testcore-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    let game = path.join("game.test");
    std::fs::write(&game, b"a game").unwrap();
    (path, game)
}

#[test]
fn it_keeps_to_the_interface() {
    let (folder, game) = folder("check");
    let checked = check(CORE, &game, &folder.join("data")).unwrap();
    assert!(checked.len() >= 8, "{checked:?}");
}

#[test]
fn its_pictures_say_which_frame_they_are_and_what_was_held() {
    let (folder, game) = folder("read");
    let mut library = Library::open(CORE, &game, &folder, &Map::new()).unwrap();
    let mut input = [Input::default(); PLAYERS];
    for frame in 1..=300u32 {
        input[0].buttons = (frame % 3) | 0x10;
        library.step(&input).unwrap();
        let (size, rgba) = library.picture();
        assert_eq!(read(size, rgba), Some((frame, ((frame % 3) | 0x10) as u8)));
        assert_eq!(library.sound().len(), SAMPLES * 2);
    }
    assert_eq!(read((1, 1), &[0; 4]), None);
}

#[test]
fn writing_its_memory_moves_the_square_and_reading_it_says_where_it_is() {
    let (folder, game) = folder("memory");
    let mut library = Library::open(CORE, &game, &folder, &Map::new()).unwrap();
    let call = |library: &mut Library, call: &str| -> Value {
        serde_json::from_str(&library.call(call)).unwrap()
    };
    // x is the second number: 3 (little-endian).
    let wrote = call(
        &mut library,
        r#"{"call": "write_memory", "region": "ram", "address": 4, "data": "03000000"}"#,
    );
    assert_eq!(wrote["ok"]["written"], 4);
    library.step(&[Input::default(); PLAYERS]).unwrap();
    let read = call(
        &mut library,
        r#"{"call": "read_memory", "region": "ram", "address": 4, "length": 4}"#,
    );
    assert_eq!(read["ok"]["data"], "03000000");
    let ((w, _), rgba) = library.picture();
    let white = |x: u32, y: u32| rgba[((y * w + x) * 4) as usize..][..3] == [255, 255, 255];
    assert!(white(3, 112) && !white(2, 112));
    let past = call(
        &mut library,
        r#"{"call": "read_memory", "region": "ram", "address": 30, "length": 4}"#,
    );
    assert_eq!(past["error"]["code"], "bad_request");
}

#[test]
fn a_setting_that_waits_for_a_reset_is_used_after_one() {
    let (folder, game) = folder("reset");
    let mut library = Library::open(CORE, &game, &folder, &Map::new()).unwrap();
    let call = |library: &mut Library, call: &str| -> Value {
        serde_json::from_str(&library.call(call)).unwrap()
    };
    assert_eq!(
        call(&mut library, r#"{"call": "set", "setting": "region", "value": "B"}"#)["ok"]["waits"],
        true
    );
    let settings = call(&mut library, r#"{"call": "settings"}"#);
    let owners: Vec<&Value> =
        settings["ok"].as_array().unwrap().iter().map(|s| &s["owner"]).collect();
    assert!(owners.iter().all(|o| *o == "core"), "a library has no app settings: {owners:?}");
    assert_eq!(call(&mut library, r#"{"call": "reset"}"#)["ok"]["how"], "power", "it waits");
    assert_eq!(call(&mut library, r#"{"call": "reset"}"#)["ok"]["how"], "button");
}

/// The C API, called as a C program calls it, through the functions that `export!` made.
#[test]
fn the_c_api_opens_steps_saves_loads_and_answers_calls() {
    let (folder, game) = folder("c");
    let game = CString::new(game.to_str().unwrap()).unwrap();
    let data = CString::new(folder.join("data").to_str().unwrap()).unwrap();
    let settings = CString::new(r#"{"colour": "Red"}"#).unwrap();
    let options = forge_c::ffi::Options::new(game.as_ptr(), data.as_ptr(), settings.as_ptr());
    assert_eq!(emuforge_interface(), forge_c::ffi::INTERFACE);
    // SAFETY: it lends a C string until the library is unloaded.
    let hello = unsafe { CStr::from_ptr(emuforge_hello()) }.to_str().unwrap();
    assert!(hello.contains("\"forge-testcore\""));
    // SAFETY: as emuforge.h says, for each call below.
    unsafe {
        let mut error = std::ptr::null_mut();
        let session = emuforge_open(&options, &mut error);
        assert!(!session.is_null() && error.is_null());
        let input = forge_c::ffi::Input {
            size: size_of::<forge_c::ffi::Input>() as u32,
            buttons: 0x08,
            axes: [0; 4],
            pressure: [0; 16],
        };
        for _ in 0..10 {
            assert_eq!(emuforge_step(session, &input, 1), 0);
        }
        let (mut w, mut h) = (0, 0);
        let picture = emuforge_picture(session, &mut w, &mut h);
        let rgba = std::slice::from_raw_parts(picture, (w * h * 4) as usize);
        assert_eq!(read((w, h), rgba), Some((10, 0x08)));
        assert_eq!(&rgba[(100 * w * 4) as usize..][..3], &COLOURS[2], "the setting was given");
        let (mut frames, mut rate) = (0, 0.0);
        assert!(!emuforge_sound(session, &mut frames, &mut rate).is_null());
        assert_eq!((frames, rate), (SAMPLES, f64::from(RATE)));
        let mut size = 0;
        let state = emuforge_save(session, &mut size);
        assert!(!state.is_null() && size > 0);
        let at_10 = rgba.to_vec();
        emuforge_step(session, &input, 1);
        assert_eq!(emuforge_load(session, state, size), 0);
        let picture = emuforge_picture(session, &mut w, &mut h);
        assert_eq!(std::slice::from_raw_parts(picture, at_10.len()), &at_10[..]);
        emuforge_free_bytes(state, size);
        assert_eq!(emuforge_load(session, b"nope".as_ptr(), 4), -1);
        let call = CString::new(r#"{"id": 3, "call": "save_state", "slot": 2}"#).unwrap();
        let answer = emuforge_call(session, call.as_ptr());
        assert_eq!(CStr::from_ptr(answer).to_str().unwrap(), r#"{"id":3,"ok":{"slot":2}}"#);
        emuforge_free(answer);
        let mut events = Vec::new();
        loop {
            let event = emuforge_next_event(session);
            if event.is_null() {
                break;
            }
            events.push(CStr::from_ptr(event).to_str().unwrap().to_owned());
            emuforge_free(event);
        }
        assert!(
            events[0].contains("game_started") && events.last().unwrap().contains("state_saved"),
            "{events:?}"
        );
        emuforge_close(session);
        let missing = CString::new("/nonexistent/game.test").unwrap();
        let options = forge_c::ffi::Options { game: missing.as_ptr(), ..options };
        assert!(emuforge_open(&options, &mut error).is_null());
        assert!(CStr::from_ptr(error).to_str().unwrap().contains("\"code\":\"failed\""));
        emuforge_free(error);
    }
}

#[test]
fn library_open_bytes_runs_without_files_and_tracks_save_data() {
    use forge_app::library::Library;
    use forge_app::standalone::{Input, PLAYERS};
    use serde_json::Map;

    let mut lib = Library::open_bytes(CORE, &[1, 2, 3, 4], "memory.test", &Map::new()).unwrap();
    assert!(!lib.save_data_dirty());
    assert!(lib.aspect() > 1.0);

    let mut input = [Input::default(); PLAYERS];
    input[0].buttons = 1 << 7; // Start increments the battery save counter.
    lib.step(&input).unwrap();
    assert!(lib.save_data_dirty());
    assert!(!lib.save_data_dirty());
    assert_eq!(lib.save_data(), Some(&1u32.to_le_bytes()[..]));

    let loaded = 9u32.to_le_bytes();
    assert!(lib.load_save_data(&loaded));
    assert!(!lib.save_data_dirty());
    assert_eq!(lib.save_data(), Some(&loaded[..]));

    // Power-cycle reset preserves in-memory battery save without touching disk.
    let reset = lib.call(r#"{"call":"reset","hard":true}"#);
    assert!(reset.contains("\"power\""), "{reset}");
    assert_eq!(lib.save_data(), Some(&loaded[..]));
}

/// Dynamic host (`forge_c::host::Found`) runs the core through zero-copy `emuforge_present` and
/// passes the full `forge_app::library::check` conformance suite.
#[test]
fn host_runs_core_dynamically_with_zero_copy_present() {
    let (folder, game) = folder("host");
    let found = forge_c::host::Found::from_table(forge_c::table!()).unwrap();
    assert_eq!(found.name, "forge-testcore");
    let id = found.identify(&game).unwrap();
    assert_eq!(id.id.len(), 40);
    let core = found.core().unwrap();
    let checked = check(core, &game, &folder.join("data")).unwrap();
    assert!(checked.len() >= 8, "{checked:?}");
}
