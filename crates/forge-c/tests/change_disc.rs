//! Another disc is put in while a core that was loaded by its C interface runs.

use std::path::{Path, PathBuf};

use forge_app::screen::Screen;
use forge_app::session::Session;
use forge_app::standalone::{Console, Core, Emulator, Input, Opens, PLAYERS, Start, Waker};
use forge_disc::{Disc, SECTOR};

static EMULATOR: Emulator = Emulator {
    name: "change-disc-test",
    version: "0.1.0",
    commit: None,
    files: &["exe"],
    buttons: &[],
    own_screen: false,
    settings: &[],
    help: "",
    load: |_, _| Err("a file".into()),
};

static CORE: Core = Core { emulator: &EMULATOR, opens: Opens::Discs(load) };

/// A console whose sound is the first byte of its disc. A frame is counted in its save.
struct Drive {
    disc: Disc,
    sound: [i16; 2],
    battery: [u8; 1],
}

fn load(disc: Disc, _start: &Start) -> Result<Box<dyn Console>, String> {
    Ok(Box::new(Drive { disc, sound: [0; 2], battery: [0] }))
}

impl Console for Drive {
    fn data(&self) -> Vec<u8> {
        self.disc.sectors().to_le_bytes().to_vec()
    }
    fn about(&self) -> (&'static str, String) {
        ("Test", String::new())
    }
    fn step(&mut self, _input: &[Input; PLAYERS]) -> Result<(), String> {
        let mut sector = [0; SECTOR];
        self.disc.read(0, &mut sector).map_err(|e| e.to_string())?;
        self.sound = [i16::from(sector[0]); 2];
        self.battery[0] += 1;
        Ok(())
    }
    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        screen.pixels(2, 2).fill(255);
        Ok(())
    }
    fn square(&self) -> f64 {
        4.0 / 3.0
    }
    fn sound(&self) -> &[i16] {
        &self.sound
    }
    fn sound_rate(&self) -> f64 {
        48_000.0
    }
    fn frame_rate(&self) -> f64 {
        60.0
    }
    fn set(&mut self, _setting: usize, _value: i32) {}
    fn save(&mut self) -> Result<Vec<u8>, String> {
        Ok(self.battery.to_vec())
    }
    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.battery.copy_from_slice(state);
        Ok(())
    }
    fn battery(&self) -> Option<&[u8]> {
        Some(&self.battery)
    }
    fn load_battery(&mut self, battery: &[u8]) -> bool {
        self.battery.copy_from_slice(battery);
        true
    }
    fn changes_discs(&self) -> bool {
        true
    }
    fn controller(&self) -> Option<String> {
        (self.sound[0] == 2).then(|| "dualshock".to_owned())
    }
    fn insert_disc(&mut self, disc: Disc) -> Result<(), String> {
        self.disc = disc;
        Ok(())
    }
}

forge_c::export!(CORE);

fn put_disc(folder: &Path, n: u8) -> PathBuf {
    let sheet = format!("FILE \"{n}.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n");
    std::fs::write(folder.join(format!("{n}.bin")), vec![n; (4 + usize::from(n)) * SECTOR])
        .unwrap();
    let path = folder.join(format!("{n}.cue"));
    std::fs::write(&path, sheet).unwrap();
    path
}

#[test]
fn another_disc_is_put_in_while_the_game_runs() {
    let folder = std::env::temp_dir().join(format!("forge-c-change-disc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let (one, two) = (put_disc(&folder, 1), put_disc(&folder, 2));
    let list = folder.join("game.m3u");
    std::fs::write(&list, "1.cue\n2.cue\n").unwrap();

    let found = forge_c::host::Found::from_table(forge_c::table!()).unwrap();
    let data = folder.join("data");
    let open = |path: &Path| {
        Session::open(found.core().unwrap(), path, &data, false, &[], Waker::none()).unwrap()
    };
    let (first, second) = (open(&one).id().to_owned(), open(&two).id().to_owned());
    assert_ne!(first, second);

    let mut session = open(&list);
    assert_eq!((session.discs(), session.id()), (&[one, two.clone()][..], first.as_str()));
    assert!(session.changes_discs());
    let input = [Input::default(); PLAYERS];
    let heard = |session: &mut Session| {
        session.step(&input).unwrap();
        session.console_ref().sound()[0]
    };
    assert_eq!(heard(&mut session), 1);
    session.save_slot(0, ((2, 2), &[255; 16])).unwrap();

    // What cannot be read changes nothing.
    assert!(session.insert_disc(&folder.join("3.cue")).is_err());
    assert_eq!((heard(&mut session), session.id()), (1, first.as_str()));

    assert_eq!(session.console_ref().controller(), None, "it does not say");
    session.insert_disc(&two).unwrap();
    assert_eq!((heard(&mut session), session.id()), (2, second.as_str()));
    assert_eq!(session.console_ref().controller().as_deref(), Some("dualshock"));
    assert_eq!((session.path(), session.title()), (two.as_path(), "2"));
    assert!(session.load_slot(0).is_err(), "the state is of the other disc");
    session.save_slot(0, ((2, 2), &[255; 16])).unwrap();
    assert!(session.load_slot(0).is_ok());

    // Off and on again: it starts with the disc that it was opened with, and its save goes on.
    session.power_cycle().unwrap();
    assert_eq!(session.battery(), Some(&[3][..]));
    assert_eq!((heard(&mut session), session.id()), (1, first.as_str()));
    assert_eq!(session.path(), list);
    drop(session);
    assert_eq!(std::fs::read(data.join("saves").join(format!("{first}.sav"))).unwrap(), [4]);
    assert!(!data.join("saves").join(format!("{second}.sav")).exists());
    let _ = std::fs::remove_dir_all(&folder);
}
