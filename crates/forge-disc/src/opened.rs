//! **Files that are opened another way than by their paths**, such as one that the player picked
//! on Android, which the app may read only through what the system's file picker gives it. Its
//! front end says how each one is opened ([`provide`]), and every file that forge reads by a path
//! is opened with [`open`], which asks it.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Opens a file again, from its start, for reading.
pub type Opener = Arc<dyn Fn() -> io::Result<File> + Send + Sync>;

static OPENERS: Mutex<Vec<(PathBuf, Opener)>> = Mutex::new(Vec::new());

/// From now on, the file at `path` is opened with `opener`, until [`withdraw`].
pub fn provide(path: &Path, opener: Opener) {
    let mut all = OPENERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(known, _)| known != path);
    all.push((path.to_owned(), opener));
}

/// The file at `path` is opened by its path again.
pub fn withdraw(path: &Path) {
    let mut all = OPENERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(known, _)| known != path);
}

/// Opens a file for reading, as its front end said ([`provide`]), or by its path.
///
/// # Errors
///
/// As [`File::open`], or what the front end's way says.
pub fn open(path: &Path) -> io::Result<File> {
    let opener = {
        let all = OPENERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.iter().find(|(known, _)| known == path).map(|(_, opener)| Arc::clone(opener))
    };
    match opener {
        Some(opener) => opener(),
        None => File::open(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_provided_file_is_opened_its_way_until_it_is_withdrawn() {
        let folder = std::env::temp_dir().join(format!("forge-disc-opened-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let real = folder.join("real.bin");
        std::fs::write(&real, b"real").expect("a file");
        let named = folder.join("nowhere.zip");
        assert!(open(&named).is_err());
        let to = real.clone();
        provide(&named, Arc::new(move || File::open(&to)));
        let mut text = String::new();
        open(&named).expect("opened its way").read_to_string(&mut text).expect("read");
        assert_eq!(text, "real");
        withdraw(&named);
        assert!(open(&named).is_err());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
