//! Savestate slots on disk: for each game, ten files with a state, each with a picture beside it.
//!
//! `states/<game>/slot<N>.state` has the state, and `slot<N>.bmp` the game's picture at that
//! moment. They are where xbemu has them.
//!
//! A console with large files that change seldom, such as a hard disk's, keeps them beside its
//! states, once each, in `states/<game>/files/`, under names of its own (by their hash, for
//! example). `slot<N>.needs` lists those that a slot's state needs, and a file that no slot
//! needs is deleted.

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
    emulator: String,
    game: String,
}

impl Slots {
    /// The slots of the game with this id, in the emulator's data folder.
    pub fn new(data_dir: &Path, emulator: &str, game: &str) -> Self {
        Self {
            folder: data_dir.join("states").join(game),
            emulator: emulator.to_owned(),
            game: game.to_owned(),
        }
    }

    fn path(&self, slot: usize, end: &str) -> PathBuf {
        self.folder.join(format!("slot{slot}.{end}"))
    }

    /// The folder of the game's states.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The file of a slot's state, whether there is one or not.
    pub fn state_path(&self, slot: usize) -> PathBuf {
        self.path(slot, "state")
    }

    /// Whether there is a state in this slot.
    pub fn is_used(&self, slot: usize) -> bool {
        self.path(slot, "state").is_file()
    }

    /// Whether the state in this slot needs files beside it ([`Slots::files`]).
    pub fn needs_files(&self, slot: usize) -> bool {
        self.path(slot, "needs").exists()
    }

    /// Deletes a slot's state, picture, and sidecar reference list, cleaning up orphaned files.
    ///
    /// # Errors
    /// A file that exists could not be removed.
    pub fn delete(&self, slot: usize) -> io::Result<()> {
        for ext in ["state", "bmp", "needs"] {
            let p = self.path(slot, ext);
            if p.exists() {
                fs::remove_file(&p)?;
            }
        }
        self.forget_unneeded();
        Ok(())
    }

    /// Saves a state, and the game's picture, which has four bytes for each dot.
    ///
    /// # Errors
    /// The state is empty, or it cannot be written. The slot is as it was then.
    pub fn save(&self, slot: usize, state: &[u8], size: (u32, u32), rgba: &[u8]) -> io::Result<()> {
        self.save_with(slot, state, size, rgba, &[])
    }

    /// **The folder where this game's states keep their large files,** made if it is not there.
    ///
    /// # Errors
    /// It cannot be made.
    pub fn files(&self) -> io::Result<PathBuf> {
        let folder = self.folder.join("files");
        fs::create_dir_all(&folder)?;
        Ok(folder)
    }

    /// Saves a state that needs these files in [`Slots::files`], and the game's picture. The
    /// files that no slot needs any more are deleted.
    ///
    /// # Errors
    /// The state is empty, a name is not one plain name, or it cannot be written. The slot is as
    /// it was then.
    pub fn save_with(
        &self,
        slot: usize,
        state: &[u8],
        size: (u32, u32),
        rgba: &[u8],
        needs: &[String],
    ) -> io::Result<()> {
        if state.is_empty() {
            return Err(io::Error::other("the console gave no state"));
        }
        if let Some(wrong) = needs.iter().find(|name| !plain(name)) {
            return Err(io::Error::other(format!("'{wrong}' is not the name of a file")));
        }
        let list: String = needs.iter().map(|name| format!("{name}\n")).collect();
        let needs = self.path(slot, "needs");
        let file = forge_state::pack(&self.emulator, &self.game, state);
        if list.is_empty() {
            replace(&self.path(slot, "state"), &file)?;
            if needs.exists() {
                fs::remove_file(&needs)?;
            }
        } else {
            // A state is never there without the list of what it needs, and what the old state
            // needed is kept until the new one is written.
            let old = fs::read_to_string(&needs).unwrap_or_default();
            replace(&needs, (old + &list).as_bytes())?;
            replace(&self.path(slot, "state"), &file)?;
            replace(&needs, list.as_bytes())?;
        }
        // Without its picture, the state is still good. One of another state is not left there.
        let picture = self.path(slot, "bmp");
        if let Err(e) = replace(&picture, &write_bmp(size, rgba)) {
            log::warn!(target: "state", "no picture for slot {slot}: {e}");
            let _ = fs::remove_file(picture);
        }
        self.forget_unneeded();
        Ok(())
    }

    /// Deletes the files beside the states that no slot needs. Nothing is deleted while a list
    /// cannot be read.
    fn forget_unneeded(&self) {
        let Ok(files) = fs::read_dir(self.folder.join("files")) else { return };
        let mut needed = Vec::new();
        for slot in 0..SLOTS {
            match fs::read_to_string(self.path(slot, "needs")) {
                Ok(list) => needed.extend(list.lines().map(str::to_owned)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!(target: "state", "slot {slot}'s list cannot be read: {e}");
                    return;
                }
            }
        }
        for file in files.flatten() {
            let name = file.file_name();
            if !name.to_str().is_some_and(|name| needed.iter().any(|n| n == name)) {
                let _ = fs::remove_file(file.path());
            }
        }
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

    /// Reads a state from a file, whole, as [`Slots::load_named`] does for a path.
    ///
    /// # Errors
    /// What is wrong, in words for the player.
    pub fn load_path(&self, path: &Path) -> Result<Vec<u8>, String> {
        self.load_file(path).map_err(|e| match e {
            LoadError::None => "there is no such file".into(),
            LoadError::Other(why) => why,
        })
    }

    fn load_file(&self, path: &Path) -> Result<Vec<u8>, LoadError> {
        let file = fs::read(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => LoadError::None,
            _ => LoadError::Other(e.to_string()),
        })?;
        let state = forge_state::unpack(&file, &self.emulator, &self.game);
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

/// Whether a name is one of a file in a folder, and nothing more.
fn plain(name: &str) -> bool {
    let path = Path::new(name);
    !name.is_empty()
        && path.components().count() == 1
        && path.file_name().is_some_and(|n| n == name)
        && !name.contains('\n')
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
    fn files_beside_states_are_deleted_when_no_slot_needs_them() {
        let slots = slots("files");
        let _ = fs::remove_dir_all(&slots.folder);
        let files = slots.files().unwrap();
        for name in ["disk", "other", "third"] {
            fs::write(files.join(name), name).unwrap();
        }
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        slots.save_with(1, &[1], (1, 1), &[0; 4], &names(&["disk", "other"])).unwrap();
        assert!(!files.join("third").exists());
        slots.save_with(2, &[2], (1, 1), &[0; 4], &names(&["disk"])).unwrap();
        assert!(files.join("other").exists());
        // Slot 1 needs nothing now: only slot 2's file is kept
        slots.save_with(1, &[3], (1, 1), &[0; 4], &[]).unwrap();
        assert!(!files.join("other").exists() && files.join("disk").exists());
        assert!(!slots.path(1, "needs").exists());
        assert_eq!(slots.load(1).unwrap(), [3]);
        let wrong = slots.save_with(3, &[3], (1, 1), &[0; 4], &names(&["../x"])).unwrap_err();
        assert_eq!(wrong.to_string(), "'../x' is not the name of a file");
        assert!(!slots.is_used(3));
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
        assert!(slots.shown()[1].as_ref().unwrap().picture.2.is_empty());
    }
}
