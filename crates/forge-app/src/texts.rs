//! **The small text files that an app keeps**: profiles, controls and layouts. They are on the disk,
//! and in a browser, which has none, in memory: its host gives them when it starts
//! ([`host_has`]), and keeps what changed ([`host_keeps`]).

use std::io;
use std::path::Path;

/// What is in a file, if there is one.
#[must_use]
pub fn read(path: &Path) -> Option<String> {
    #[cfg(not(target_family = "wasm"))]
    {
        std::fs::read_to_string(path).ok()
    }
    #[cfg(target_family = "wasm")]
    {
        in_memory::with(|kept| kept.all.get(&in_memory::name(path)).cloned())
    }
}

/// Writes a file whole, and its folder if need be.
///
/// # Errors
/// It cannot be written.
pub fn write(path: &Path, text: &str) -> io::Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        crate::files::replace(path, text.as_bytes())
    }
    #[cfg(target_family = "wasm")]
    {
        in_memory::change(path, Some(text.to_owned()));
        Ok(())
    }
}

/// Takes a file away, if it is there.
///
/// # Errors
/// It cannot be taken away.
pub fn remove(path: &Path) -> io::Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
    #[cfg(target_family = "wasm")]
    {
        in_memory::change(path, None);
        Ok(())
    }
}

/// The files in a folder.
#[must_use]
pub fn list(folder: &Path) -> Vec<std::path::PathBuf> {
    #[cfg(not(target_family = "wasm"))]
    {
        let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
        all.map(|entry| entry.path()).filter(|path| path.is_file()).collect()
    }
    #[cfg(target_family = "wasm")]
    {
        let all = in_memory::with(|kept| kept.all.keys().cloned().collect::<Vec<_>>());
        let all = all.into_iter().map(std::path::PathBuf::from);
        let folder = std::path::PathBuf::from(in_memory::name(folder));
        all.filter(|path| path.parent() == Some(&folder)).collect()
    }
}

#[cfg(target_family = "wasm")]
pub use in_memory::{host_has, host_keeps};

#[cfg(target_family = "wasm")]
mod in_memory {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Component, Path};
    use std::sync::{Mutex, PoisonError};

    pub(super) struct Kept {
        pub(super) all: BTreeMap<String, String>,
        changed: BTreeSet<String>,
    }

    static KEPT: Mutex<Kept> =
        Mutex::new(Kept { all: BTreeMap::new(), changed: BTreeSet::new() });

    pub(super) fn with<T>(f: impl FnOnce(&mut Kept) -> T) -> T {
        f(&mut KEPT.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// A path as a name: its parts, with `/` between them.
    pub(super) fn name(path: &Path) -> String {
        let parts = path.components().filter_map(|part| match part {
            Component::Normal(part) => part.to_str(),
            _ => None,
        });
        parts.collect::<Vec<_>>().join("/")
    }

    pub(super) fn change(path: &Path, text: Option<String>) {
        let name = name(path);
        with(|kept| {
            if kept.all.get(&name) == text.as_ref() {
                return;
            }
            kept.changed.insert(name.clone());
            match text {
                Some(text) => drop(kept.all.insert(name, text)),
                None => drop(kept.all.remove(&name)),
            }
        });
    }

    /// These are all files that the host has.
    pub fn host_has(files: BTreeMap<String, String>) {
        with(|kept| *kept = Kept { all: files, changed: BTreeSet::new() });
    }

    /// What changed since it was asked the last time: each file's text, or nothing for one that is
    /// gone.
    #[must_use]
    pub fn host_keeps() -> BTreeMap<String, Option<String>> {
        with(|kept| {
            let changed = std::mem::take(&mut kept.changed);
            changed.into_iter().map(|name| (name.clone(), kept.all.get(&name).cloned())).collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_listed_and_taken_away() {
        let home = std::env::temp_dir().join(format!("forge-texts-{}", std::process::id()));
        let path = home.join("core_settings/nesemu.json");
        assert_eq!(read(&path), None);
        write(&path, "one").expect("written");
        write(&path, "two").expect("written");
        assert_eq!(read(&path).as_deref(), Some("two"));
        assert_eq!(list(path.parent().expect("a folder")), std::slice::from_ref(&path));
        remove(&path).expect("removed");
        remove(&path).expect("it is gone already");
        assert_eq!(read(&path), None);
        let _ = std::fs::remove_dir_all(home);
    }
}
