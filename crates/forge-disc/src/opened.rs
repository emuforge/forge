//! **Files that are opened another way than by their paths**, such as one that the player picked
//! on Android, which the app may read only through what the system's file picker gives it. Its
//! front end says how each one is opened ([`provide`]), or every file in a folder
//! ([`provide_folder`], for a folder that Android's folder picker gave), and every file that forge
//! reads by a path is opened with [`open`], which asks it.
//!
//! **A game that is not on this computer** has no [`File`]: its front end gives what reads it by
//! its places ([`provide_sources`]), such as from a server. What can read a game from there opens it
//! with [`open_source`] or [`open_at`], which open any other file too.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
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

/// Bytes that are read by their places, from any thread.
pub trait ReadAt: Send + Sync {
    /// How many there are.
    fn size(&self) -> u64;

    /// Reads all of `bytes` from `offset` on. It waits until they are there.
    ///
    /// # Errors
    ///
    /// They are not all in it, or cannot be read.
    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()>;
}

/// Opens what has the bytes of the file at a path.
pub type SourceOpener = Arc<dyn Fn(&Path) -> io::Result<Arc<dyn ReadAt>> + Send + Sync>;

static SOURCES: Mutex<Vec<(PathBuf, SourceOpener)>> = Mutex::new(Vec::new());

/// From now on, the files under `root` are read through what `opener` gives for their paths, until
/// [`withdraw_sources`]. They are no files of this computer, so [`open`] does not find them.
pub fn provide_sources(root: &Path, opener: SourceOpener) {
    let mut all = SOURCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(known, _)| known != root);
    all.push((root.to_owned(), opener));
}

/// The files under `root` are no longer read through `opener`. Another one that was provided for
/// them since then stays.
pub fn withdraw_sources(root: &Path, opener: &SourceOpener) {
    let mut all = SOURCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(known, its)| known != root || !Arc::ptr_eq(its, opener));
}

fn source_of(path: &Path) -> Option<SourceOpener> {
    let all = SOURCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.iter()
        .filter(|(root, _)| path.starts_with(root))
        .max_by_key(|(root, _)| root.components().count())
        .map(|(_, opener)| Arc::clone(opener))
}

/// Whether the file at `path` is read through a source ([`provide_sources`]).
#[must_use]
pub fn has_source(path: &Path) -> bool {
    source_of(path).is_some()
}

/// Opens a file to be read by its places: through its source, or as [`open`] does.
///
/// # Errors
///
/// As [`open`], or what the source says.
pub fn open_at(path: &Path) -> io::Result<Arc<dyn ReadAt>> {
    match source_of(path) {
        Some(opener) => opener(path),
        None => Ok(Arc::new(Placed::new(open(path)?)?)),
    }
}

/// Opens a file to be read from its start on: through its source, or as [`open`] does.
///
/// # Errors
///
/// As [`open`], or what the source says.
pub fn open_source(path: &Path) -> io::Result<Box<dyn crate::Source>> {
    match source_of(path) {
        Some(opener) => Ok(Box::new(Reader { of: opener(path)?, place: 0 })),
        None => Ok(Box::new(open(path)?)),
    }
}

/// The file with this name in a folder. A sheet that was made on Windows can have other capitals
/// than its files: when there is none with them, it is the one that differs only by those.
#[must_use]
pub fn beside(folder: &Path, name: &str) -> PathBuf {
    let path = folder.join(name);
    if has_source(&path) || path.exists() {
        return path;
    }
    let same = |file: &std::ffi::OsString| {
        file.to_str().is_some_and(|file| file.to_lowercase() == name.to_lowercase())
    };
    let mut files =
        std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.file_name());
    files.find(same).map_or(path, |file| folder.join(file))
}

/// A file that is read by its places.
struct Placed {
    #[cfg(unix)]
    file: File,
    #[cfg(not(unix))]
    file: Mutex<File>,
    size: u64,
}

impl Placed {
    fn new(file: File) -> io::Result<Self> {
        let size = file.metadata()?.len();
        #[cfg(not(unix))]
        let file = Mutex::new(file);
        Ok(Self { file, size })
    }
}

impl ReadAt for Placed {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_exact_at(&self.file, bytes, offset)
        }
        #[cfg(not(unix))]
        {
            let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(bytes)
        }
    }
}

/// Reads a [`ReadAt`] from its start on.
struct Reader {
    of: Arc<dyn ReadAt>,
    place: u64,
}

impl Read for Reader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = self.of.size().saturating_sub(self.place);
        let length = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        if length > 0 {
            self.of.read_at(self.place, &mut bytes[..length])?;
            self.place += length as u64;
        }
        Ok(length)
    }
}

impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let place = match to {
            SeekFrom::Start(place) => Some(place),
            SeekFrom::End(by) => self.of.size().checked_add_signed(by),
            SeekFrom::Current(by) => self.place.checked_add_signed(by),
        };
        self.place = place.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Made(Vec<u8>);

    impl ReadAt for Made {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }

        fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
            let from = usize::try_from(offset).map_err(io::Error::other)?;
            let there = self.0.get(from..from + bytes.len()).ok_or(io::ErrorKind::UnexpectedEof)?;
            bytes.copy_from_slice(there);
            Ok(())
        }
    }

    #[test]
    fn a_source_is_read_as_a_file_is() {
        let root = Path::new("/nowhere/server");
        let made: Vec<u8> = (0..70_000u32).map(|n| ((n * 7) >> 3) as u8).collect();
        let (bytes, only) = (made.clone(), root.join("a.bin"));
        let opener: SourceOpener = Arc::new(move |path| {
            let known = path == only;
            known
                .then(|| Arc::new(Made(bytes.clone())) as Arc<dyn ReadAt>)
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        });
        let before: SourceOpener = Arc::new(|_| Err(io::ErrorKind::NotFound.into()));
        provide_sources(root, before.clone());
        provide_sources(root, opener.clone());
        withdraw_sources(root, &before);
        let path = root.join("a.bin");
        assert!(has_source(&path) && !has_source(Path::new("/nowhere/a.bin")));
        assert!(open(&path).is_err(), "it is no file");
        assert!(open_source(&root.join("b.bin")).is_err());
        let mut read = Vec::new();
        let mut source = open_source(&path).expect("a source");
        source.read_to_end(&mut read).expect("read");
        assert!(read == made);
        assert_eq!(source.read(&mut [0; 4]).expect("its end"), 0);
        assert_eq!(source.seek(SeekFrom::End(-3)).expect("a place"), made.len() as u64 - 3);
        assert!(source.seek(SeekFrom::Current(i64::MIN)).is_err());
        let mut four = [0; 4];
        assert!(source.read_exact(&mut four).is_err());
        open_at(&path).expect("a source").read_at(60_000, &mut four).expect("read");
        assert_eq!(four, made[60_000..60_004]);
        withdraw_sources(root, &opener);
        assert!(open_source(&path).is_err());
    }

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
