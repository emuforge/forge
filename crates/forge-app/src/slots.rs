//! Savestate slots on disk: for each game, ten files with a state, each with a picture beside it.
//!
//! `states/<game>/slot<N>.state` has the state, and `slot<N>.bmp` the game's picture at that
//! moment. They are where xbemu has them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use forge_menu::{SLOTS, Slot};

use crate::basics::ago;
use crate::files::{read_bmp, replace, write_bmp};

/// More than any picture in a slot has. Others are not read.
const LARGEST: u64 = 32 << 20;

/// The slots of one game.
#[derive(Clone, Debug)]
pub struct Slots {
    folder: PathBuf,
    emulator: &'static str,
    game: String,
}

impl Slots {
    /// The slots of the game with this id, in the emulator's data folder.
    pub fn new(data_dir: &Path, emulator: &'static str, game: &str) -> Self {
        Self { folder: data_dir.join("states").join(game), emulator, game: game.to_owned() }
    }

    fn path(&self, slot: usize, end: &str) -> PathBuf {
        self.folder.join(format!("slot{slot}.{end}"))
    }

    /// Whether there is a state in this slot.
    pub fn is_used(&self, slot: usize) -> bool {
        self.path(slot, "state").is_file()
    }

    /// Saves a state, and the game's picture, which has four bytes for each dot.
    ///
    /// # Errors
    /// The state is empty, or it cannot be written. The slot is as it was then.
    pub fn save(&self, slot: usize, state: &[u8], size: (u32, u32), rgba: &[u8]) -> io::Result<()> {
        if state.is_empty() {
            return Err(io::Error::other("the console gave no state"));
        }
        let file = forge_state::pack(self.emulator, &self.game, state);
        replace(&self.path(slot, "state"), &file)?;
        // Without its picture, the state is still good. One of another state is not left there.
        let picture = self.path(slot, "bmp");
        if let Err(e) = replace(&picture, &write_bmp(size, rgba)) {
            log::warn!(target: "state", "no picture for slot {slot}: {e}");
            let _ = fs::remove_file(picture);
        }
        Ok(())
    }

    /// Reads the state in a slot.
    ///
    /// # Errors
    /// What is wrong, in words for the player.
    pub fn load(&self, slot: usize) -> Result<Vec<u8>, String> {
        match self.load_file(&self.path(slot, "state")) {
            Err(LoadError::None) => Err("the slot is empty".into()),
            Err(LoadError::Other(why)) => Err(why),
            Ok(state) => Ok(state),
        }
    }

    /// Reads a state by its slot's number or its file's path, as the command line has it.
    ///
    /// # Errors
    /// What is wrong, in words for the player.
    pub fn load_named(&self, name: &str) -> Result<Vec<u8>, String> {
        match name.parse() {
            Ok(slot) if slot < SLOTS => self.load(slot),
            _ => self.load_file(Path::new(name)).map_err(|e| match e {
                LoadError::None => "there is no such file".into(),
                LoadError::Other(why) => why,
            }),
        }
    }

    fn load_file(&self, path: &Path) -> Result<Vec<u8>, LoadError> {
        let file = fs::read(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => LoadError::None,
            _ => LoadError::Other(e.to_string()),
        })?;
        let state = forge_state::unpack(&file, self.emulator, &self.game);
        state.map(<[u8]>::to_vec).map_err(LoadError::Other)
    }

    /// The picture of a slot's state: its size, and four bytes for each dot.
    pub fn picture(&self, slot: usize) -> Option<((u32, u32), Vec<u8>)> {
        let path = self.path(slot, "bmp");
        let size = fs::metadata(&path).ok()?.len();
        if size > LARGEST {
            return None;
        }
        read_bmp(&fs::read(path).ok()?)
    }

    /// What the menu shows.
    pub fn shown(&self) -> [Option<Slot>; SLOTS] {
        std::array::from_fn(|slot| {
            let saved = fs::metadata(self.path(slot, "state")).ok()?;
            let time = saved.modified().ok();
            let age = time.and_then(|time| SystemTime::now().duration_since(time).ok());
            let ((width, height), rgba) = self.picture(slot).unwrap_or_default();
            Some(Slot { when: ago(age.unwrap_or_default()), picture: (width, height, rgba) })
        })
    }
}

enum LoadError {
    None,
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(name: &str) -> Slots {
        let folder =
            std::env::temp_dir().join(format!("forge-slots-{}-{name}", std::process::id()));
        Slots::new(&folder, "emu", "game")
    }

    #[test]
    fn a_state_and_its_picture_are_there_for_the_next_run() {
        let rgba = [1, 2, 3, 255, 4, 5, 6, 255];
        slots("next").save(3, &[7, 8], (2, 1), &rgba).unwrap();
        let slots = slots("next");
        assert_eq!(slots.load(3).unwrap(), [7, 8]);
        assert_eq!(slots.load_named("3").unwrap(), [7, 8]);
        let path = slots.path(3, "state").display().to_string();
        assert_eq!(slots.load_named(&path).unwrap(), [7, 8]);
        assert!(slots.is_used(3) && !slots.is_used(4));
        let shown = slots.shown();
        assert_eq!(shown.iter().flatten().count(), 1);
        let expected = Slot { when: "just now".into(), picture: (2, 1, rgba.to_vec()) };
        assert_eq!(shown[3], Some(expected));
    }

    #[test]
    fn what_is_wrong_with_a_slot_is_said() {
        let slots = slots("wrong");
        assert_eq!(slots.load(0).unwrap_err(), "the slot is empty");
        let empty = slots.save(0, &[], (1, 1), &[0; 4]).unwrap_err();
        assert_eq!(
            (empty.to_string(), slots.is_used(0)),
            ("the console gave no state".into(), false)
        );
        assert_eq!(slots.load_named("none.state").unwrap_err(), "there is no such file");
        slots.save(1, &[1], (1, 1), &[0; 4]).unwrap();
        fs::write(slots.path(1, "state"), "not a state").unwrap();
        assert_eq!(slots.load(1).unwrap_err(), "this is not a savestate");
        fs::write(slots.path(1, "bmp"), "not a picture").unwrap();
        assert_eq!(slots.shown()[1].as_ref().unwrap().picture.2, []);
    }
}
