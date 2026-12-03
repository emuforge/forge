//! **Files that are opened another way than by their paths**, such as one that the player picked
//! on Android, which the app may read only through what the system's file picker gives it. Its
//! front end says how each one is opened ([`provide`]), or every file in a folder
//! ([`provide_folder`], for a folder that Android's folder picker gave), and every file that forge
//! reads by a path is opened with [`open`], which asks it.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Opens a file again, from its start, for reading.
pub type Opener = Arc<dyn Fn() -> io::Result<File> + Send + Sync>;

static OPENERS: Mutex<Vec<(PathBuf, Opener)>> = Mutex::new(Vec::new());

/// Opens a file in a folder, by its path in the folder, from its start, for reading.
pub type FolderOpener = Arc<dyn Fn(&Path) -> io::Result<File> + Send + Sync>;

static FOLDERS: Mutex<Vec<(PathBuf, FolderOpener)>> = Mutex::new(Vec::new());

/// From now on, every file under `root` is opened with `opener`, which is given its path under
/// `root`, until [`withdraw_folder`]. A file that [`provide`] names is still opened its own way.
pub fn provide_folder(root: &Path, opener: FolderOpener) {
    let mut all = FOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(known, _)| known != root);
    all.push((root.to_owned(), opener));
}

/// The files under `root` are opened by their paths again.
pub fn withdraw_folder(root: &Path) {
    let mut all = FOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(known, _)| known != root);
}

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
    if let Some(opener) = opener {
        return opener();
    }
    // The innermost folder that has a way of its own.
    let folder = {
        let all = FOLDERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.iter()
            .filter_map(|(root, opener)| Some((path.strip_prefix(root).ok()?, root, opener)))
            .max_by_key(|(_, root, _)| root.components().count())
            .map(|(inside, _, opener)| (inside.to_owned(), Arc::clone(opener)))
    };
    match folder {
        Some((inside, opener)) => opener(&inside),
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

    #[test]
    fn the_files_of_a_provided_folder_are_opened_its_way_by_their_paths_in_it() {
        let folder =
            std::env::temp_dir().join(format!("forge-disc-opened-folder-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("disc")).expect("a folder");
        std::fs::write(folder.join("disc/track.bin"), b"track").expect("a file");
        let root = Path::new("/nowhere/tree");
        let real = folder.clone();
        provide_folder(root, Arc::new(move |inside: &Path| File::open(real.join(inside))));
        let mut text = String::new();
        let named = root.join("disc/track.bin");
        open(&named).expect("opened its way").read_to_string(&mut text).expect("read");
        assert_eq!(text, "track");
        assert!(open(Path::new("/nowhere/other/disc/track.bin")).is_err());
        withdraw_folder(root);
        assert!(open(&named).is_err());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
