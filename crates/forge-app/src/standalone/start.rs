//! What a console is turned on with besides its game: the values of its settings, and what was
//! kept for it. It asks for what it has, while it is made, so that it is made once.

use std::cell::RefCell;
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use forge_menu::{Files, Values};

use super::{PLAYERS, Setting, Waker};
use crate::files::game_id;

/// Named companion files available alongside the loaded game (such as MSU-1 `.msu`/`.pcm`,
/// MD+/MSU-MD audio tracks, HDNes packs, palettes, or overlays).
///
/// Supports both in-memory mounts (WebAssembly `emuforge_mount_file` and `.zip` archive siblings)
/// and lazy on-demand reads from the loaded ROM's parent directory on native hosts. Zero I/O
/// happens unless a core or extra asks for a companion file.
#[derive(Clone, Debug, Default)]
pub struct CompanionFiles {
    /// Parent directory of the game file on native hosts (read lazily on demand).
    dir: Option<PathBuf>,
    /// In-memory named companion files (checked before `dir`).
    memory: Arc<Vec<(String, Arc<[u8]>)>>,
}

impl CompanionFiles {
    /// No companion files.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Companion files resolved lazily from `dir` on disk.
    #[must_use]
    pub fn from_dir(dir: PathBuf) -> Self {
        Self { dir: Some(dir), memory: Arc::new(Vec::new()) }
    }

    /// Companion files held in memory (such as from WebAssembly mounts or a `.zip` archive).
    #[must_use]
    pub fn from_memory(files: Vec<(String, Arc<[u8]>)>) -> Self {
        Self { dir: None, memory: Arc::new(files) }
    }

    /// Adds in-memory companion files ahead of any disk directory lookup.
    #[must_use]
    pub fn with_memory(mut self, mut extra: Vec<(String, Arc<[u8]>)>) -> Self {
        if extra.is_empty() {
            return self;
        }
        let mut combined = (*self.memory).clone();
        combined.append(&mut extra);
        self.memory = Arc::new(combined);
        self
    }

    /// The folder of the game on a native host, whose files are read when they are asked for.
    #[must_use]
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The files held in memory, by the names they were given (WebAssembly mounts, siblings
    /// from a `.zip`). A core that looks through all files it was given (an arcade set's ROMs
    /// by checksum) reads these and [`Self::dir`].
    #[must_use]
    pub fn in_memory(&self) -> &[(String, Arc<[u8]>)] {
        &self.memory
    }

    /// Whether there are neither in-memory files nor a backing directory.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dir.is_none() && self.memory.is_empty()
    }

    /// Reads a companion file by exact relative name or basename (case-insensitive).
    /// Path traversal (`..` or absolute paths) is refused.
    #[must_use]
    pub fn read(&self, name: &str) -> Option<Arc<[u8]>> {
        if name.is_empty() || !is_safe_rel_path(name) {
            return None;
        }
        let norm = normalize_rel(name);
        // Check exact relative path match in memory first, then basename match.
        if let Some((_, bytes)) = self.memory.iter().find(|(n, _)| normalize_rel(n) == norm) {
            return Some(Arc::clone(bytes));
        }
        let base = basename(&norm);
        if let Some((_, bytes)) =
            self.memory.iter().find(|(n, _)| basename(&normalize_rel(n)) == base)
        {
            return Some(Arc::clone(bytes));
        }
        // Native disk fallback: direct relative path, then case-insensitive sibling scan.
        let dir = self.dir.as_ref()?;
        let direct = dir.join(name);
        if let Ok(bytes) = std::fs::read(&direct) {
            return Some(Arc::from(bytes));
        }
        let entries = std::fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let fname = entry.file_name();
            if fname.to_string_lossy().eq_ignore_ascii_case(base)
                && entry.path().is_file()
                && let Ok(bytes) = std::fs::read(entry.path())
            {
                return Some(Arc::from(bytes));
            }
        }
        None
    }

    /// Opens a companion file to be read in place, a part at a time, without reading it whole:
    /// for disk images too large to keep in memory, such as an arcade set's
    /// `kinst/kinst.chd`. `name` is a path under the game's folder, and each of its parts is
    /// matched without regard to case. A file held in memory is matched by its whole path only.
    /// Path traversal (`..` or absolute paths) is refused.
    #[must_use]
    pub fn open(&self, name: &str) -> Option<Box<dyn forge_disc::Source>> {
        if name.is_empty() || !is_safe_rel_path(name) {
            return None;
        }
        let norm = normalize_rel(name);
        if let Some((_, bytes)) = self.memory.iter().find(|(n, _)| normalize_rel(n) == norm) {
            return Some(Box::new(io::Cursor::new(Arc::clone(bytes))));
        }
        let dir = self.dir.as_ref()?;
        // On Unix a folder opens too, and is no companion.
        let file = |path: &Path| {
            let file = forge_disc::opened::open(path).ok()?;
            file.metadata().is_ok_and(|of| !of.is_dir()).then_some(file)
        };
        let file = file(&dir.join(name)).or_else(|| file(&find_ignoring_case(dir, &norm)?))?;
        Some(Box::new(io::BufReader::new(file)))
    }

    /// Lists known companion filenames (in-memory names plus top-level files in the backing dir).
    #[must_use]
    pub fn list(&self) -> Vec<String> {
        let mut out: Vec<String> = self.memory.iter().map(|(n, _)| n.clone()).collect();
        if let Some(dir) = &self.dir
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                if entry.path().is_file()
                    && let Ok(name) = entry.file_name().into_string()
                    && !out.iter().any(|existing| existing.eq_ignore_ascii_case(&name))
                {
                    out.push(name);
                }
            }
        }
        out.sort_by_key(|n| n.to_ascii_lowercase());
        out
    }

    /// Lists companion filenames whose extension matches `ext` (without leading dot, case-insensitive).
    #[must_use]
    pub fn find_by_ext(&self, ext: &str) -> Vec<String> {
        self.list()
            .into_iter()
            .filter(|name| name.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case(ext)))
            .collect()
    }
}

fn is_safe_rel_path(name: &str) -> bool {
    let p = Path::new(name);
    if p.is_absolute() {
        return false;
    }
    !name.split(['/', '\\']).any(|seg| seg == "..")
}

/// The path under `dir` whose parts are those of `norm` (lowercase, `/` between them) in any case.
fn find_ignoring_case(dir: &Path, norm: &str) -> Option<PathBuf> {
    let mut at = dir.to_path_buf();
    for part in norm.split('/').filter(|part| !part.is_empty() && *part != ".") {
        let exact = at.join(part);
        at = if exact.exists() {
            exact
        } else {
            std::fs::read_dir(&at)
                .ok()?
                .flatten()
                .find(|entry| entry.file_name().to_string_lossy().eq_ignore_ascii_case(part))?
                .path()
        };
    }
    at.is_file().then_some(at)
}

fn normalize_rel(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches("./").to_ascii_lowercase()
}

fn basename(norm: &str) -> &str {
    norm.rsplit('/').next().unwrap_or(norm)
}

/// What a console is turned on with: the values of its own settings, and its saves, which it asks
/// for. [`super::Load`] and [`super::LoadDisc`] are given it.
///
/// It is the settings' values too, by their places in the console's list (`start[REGION]`), as
/// those were all that a console was given before.
///
/// A console that asks for none of the saves gets its game's save from
/// [`super::Console::load_battery`] after it is made, as before.
#[derive(Debug)]
pub struct Start {
    settings: Vec<i32>,
    /// The console's own settings, with the files that were found ([`super::find_files`]).
    own: &'static [Setting],
    data_dir: PathBuf,
    /// Optional game filename (or inner ZIP entry name), for region / variant detection.
    game_name: Option<String>,
    /// Named companion files available alongside the game (MSU-1, MD+, HDNes, palettes, overlays).
    companions: CompanionFiles,
    /// What the console that is turned on again had: its battery and the player's own saves.
    now: Option<Now>,
    asked: RefCell<Asked>,
    waker: Waker,
}

/// What a console had, when it is turned on again.
#[derive(Clone, Debug, Default)]
pub(crate) struct Now {
    pub battery: Option<Vec<u8>>,
    pub cards: [Option<Vec<u8>>; PLAYERS],
}

/// What the console asked for: where each is kept, and what it was given.
#[derive(Clone, Debug, Default)]
pub(crate) struct Asked {
    pub battery: Option<(PathBuf, Option<Vec<u8>>)>,
    pub cards: [Option<(PathBuf, Option<Vec<u8>>)>; PLAYERS],
}

impl Deref for Start {
    type Target = [i32];

    fn deref(&self) -> &[i32] {
        &self.settings
    }
}

impl Start {
    /// The console's settings, with its files in this folder.
    pub(super) fn new(settings: &[i32], data_dir: &Path, now: Option<Now>, waker: Waker) -> Self {
        let settings = settings.to_vec();
        let asked = RefCell::default();
        Self {
            settings,
            own: &[],
            data_dir: data_dir.into(),
            game_name: None,
            companions: CompanionFiles::empty(),
            now,
            asked,
            waker,
        }
    }

    /// Attaches companion files (sibling disk directory, ZIP entries, or Wasm host mounts).
    #[must_use]
    pub fn with_companions(self, companions: CompanionFiles) -> Self {
        Self { companions, ..self }
    }

    /// All companion files available alongside the loaded game.
    #[must_use]
    pub fn companions(&self) -> &CompanionFiles {
        &self.companions
    }

    /// Reads one companion file by relative name or basename (case-insensitive).
    #[must_use]
    pub fn companion(&self, name: &str) -> Option<Arc<[u8]>> {
        self.companions.read(name)
    }

    /// Sets the game's filename (or inner archive entry name) for [`Start::game_name`].
    #[must_use]
    pub fn with_game_name(self, name: impl Into<String>) -> Self {
        let name = name.into();
        let game_name = if name.is_empty() { None } else { Some(name) };
        Self { game_name, ..self }
    }

    /// The game's filename (or inner archive entry name when unpacked from a `.zip`), when known.
    /// Cores that need the filename for region auto-detection or file-extension disambiguation
    /// (such as `.gg` vs `.sms`, `.sc` vs `.sg`, or `.sgx`) can read it here on both native hosts
    /// and WebAssembly.
    #[must_use]
    pub fn game_name(&self) -> Option<&str> {
        self.game_name.as_deref()
    }

    /// With the console's own settings, as whatever runs it found their files
    /// ([`super::find_files`]), for [`Start::files`].
    #[must_use]
    pub fn with_settings(self, own: &'static [Setting]) -> Self {
        Self { own, ..self }
    }

    /// Sets the [`Waker`] used by a live (`Pace::Own`) console to signal that a new picture is
    /// ready.
    #[must_use]
    pub fn with_waker(self, waker: Waker) -> Self {
        Self { waker, ..self }
    }

    /// **The choices and the player's files of a setting of files** ([`Values::Files`]), by its
    /// place in the console's list: [`Files::path`] says which file a value is. A console keeps
    /// it, to know the file when the setting changes. None for any other setting.
    #[must_use]
    pub fn files(&self, setting: usize) -> Option<Files> {
        match self.own.get(setting)?.values {
            Values::Files(files) => Some(files),
            _ => None,
        }
    }

    /// For a console that is made only to test it: with these settings, and no saves.
    #[must_use]
    pub fn for_tests(settings: &[i32]) -> Self {
        let nowhere = Path::new("/nonexistent/forge-app");
        Self::new(settings, nowhere, Some(Now::default()), Waker::none())
    }

    /// **For whatever runs a console without the app,** such as the libretro adapter: with these
    /// values of its settings, and its saves in `data_dir` as the app keeps them (`saves/` and
    /// `cards/`). [`Start::asked_for`] says which the console asked for.
    #[must_use]
    pub fn in_folder(settings: &[i32], data_dir: &Path) -> Self {
        Self::new(settings, data_dir, None, Waker::none())
    }

    /// Which saves the console asked for, after it was made: its game's (its battery), and the
    /// player's own for each port. Whatever runs it keeps those, and gives a game's save that it
    /// did not ask for with [`super::Console::load_battery`].
    #[must_use]
    pub fn asked_for(&self) -> (bool, [bool; PLAYERS]) {
        let asked = self.asked.borrow();
        (asked.battery.is_some(), asked.cards.each_ref().map(Option::is_some))
    }

    /// **What wakes the app** when a console that runs by itself ([`super::Pace::Own`]) has a
    /// new picture. It can be called from any thread.
    #[must_use]
    pub fn waker(&self) -> Waker {
        self.waker.clone()
    }

    /// **A folder of the console's own** in the app's data folder, made if it is not there: for
    /// what it keeps that is not a save of the game or of a port, such as a hard disk or caches.
    /// What is in it is the console's to say. `--data-dir` moves it with the rest.
    ///
    /// # Errors
    /// The name is not one plain name, or the folder cannot be made.
    pub fn folder(&self, name: &str) -> Result<PathBuf, String> {
        let plain = !name.is_empty()
            && Path::new(name).components().count() == 1
            && Path::new(name).file_name().is_some_and(|n| n == name);
        if !plain {
            return Err(format!("'{name}' is not one plain name of a folder"));
        }
        let path = self.data_dir.join(name);
        std::fs::create_dir_all(&path)
            .map_err(|e| format!("cannot make the folder {}: {e}", path.display()))?;
        Ok(path)
    }

    /// The emulator's data directory (where saves, cards, states, and per-core data live).
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The values of the console's own settings, by their places in its list.
    #[must_use]
    pub fn settings(&self) -> &[i32] {
        &self.settings
    }

    /// The game's own save from before (its battery), for the game whose [`Console::data`] this
    /// is. It is `None` when there is none yet. The app keeps what [`Console::battery`] has from
    /// then on.
    ///
    /// [`Console::data`]: super::Console::data
    /// [`Console::battery`]: super::Console::battery
    ///
    /// # Errors
    /// It cannot be read, in words for the player. The console is not turned on then, so that
    /// the save is never written over.
    pub fn battery(&self, data: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let path = self.data_dir.join("saves").join(format!("{}.sav", game_id(data)));
        let kept = match &self.now {
            Some(now) => now.battery.clone(),
            None => {
                read(&path).map_err(|e| format!("cannot read the save {}: {e}", path.display()))?
            }
        };
        self.asked.borrow_mut().battery = Some((path, kept.clone()));
        Ok(kept)
    }

    /// The player's own save for a port, from before: what a memory card or a Controller Pak
    /// keeps, whatever game is played. It is `None` when there is none yet. The app keeps what
    /// [`Console::card`] has for that port from then on, and nothing for a port that was not
    /// asked for.
    ///
    /// [`Console::card`]: super::Console::card
    ///
    /// # Errors
    /// It cannot be read, in words for the player. The console is not turned on then, so that
    /// the save is never written over.
    ///
    /// # Panics
    /// When there is no such port.
    pub fn card(&self, port: usize) -> Result<Option<Vec<u8>>, String> {
        assert!(port < PLAYERS, "there are {PLAYERS} ports");
        let path = card_path(&self.data_dir, port);
        let kept = match &self.now {
            Some(now) => now.cards[port].clone(),
            None => read(&path).map_err(|e| {
                format!(
                    "cannot read the player's save for port {} ({}): {e}",
                    port + 1,
                    path.display()
                )
            })?,
        };
        self.asked.borrow_mut().cards[port] = Some((path, kept.clone()));
        Ok(kept)
    }

    /// What a console that cannot use the game's save says, so that the player knows which
    /// file it is and that it is left alone.
    #[must_use]
    pub fn wrong_save(&self, why: &str) -> String {
        let asked = self.asked.borrow();
        let path =
            asked.battery.as_ref().map_or(String::new(), |(path, _)| path.display().to_string());
        format!("the save {path} does not fit this game: {why}. Move it away to start without it")
    }

    /// The same for the player's own save for a port.
    #[must_use]
    pub fn wrong_card(&self, port: usize, why: &str) -> String {
        let path = card_path(&self.data_dir, port.min(PLAYERS - 1));
        format!(
            "the player's save for port {} ({}) cannot be used: {why}. Move it away to start without it",
            port + 1,
            path.display()
        )
    }

    /// What was asked for.
    pub(super) fn asked(&self) -> Asked {
        self.asked.borrow().clone()
    }
}

/// Where the player's own save for a port is.
pub(super) fn card_path(data_dir: &Path, port: usize) -> PathBuf {
    data_dir.join("cards").join(format!("port{}.sav", port + 1))
}

/// A file, or `None` when there is none.
fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("forge-start-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn it_is_the_settings_as_before() {
        let start = Start::for_tests(&[3, 1]);
        let old = |settings: &[i32]| settings[0] + settings[1];
        assert_eq!((old(&start), start[1], start.settings()), (4, 1, &[3, 1][..]));
    }

    #[test]
    fn saves_are_read_by_the_game_s_id_and_ports_and_what_was_asked_is_known() {
        let folder = folder("read");
        let id = game_id(b"game");
        std::fs::create_dir_all(folder.join("saves")).unwrap();
        std::fs::write(folder.join("saves").join(format!("{id}.sav")), [1, 2]).unwrap();
        std::fs::create_dir_all(folder.join("cards")).unwrap();
        std::fs::write(folder.join("cards/port2.sav"), [7]).unwrap();
        let start = Start::new(&[], &folder, None, Waker::none());
        assert_eq!(start.battery(b"game").unwrap(), Some(vec![1, 2]));
        assert_eq!(start.card(0).unwrap(), None);
        assert_eq!(start.card(1).unwrap(), Some(vec![7]));
        let asked = start.asked();
        assert_eq!(asked.battery.unwrap().1, Some(vec![1, 2]));
        assert_eq!(
            asked.cards.each_ref().map(|c| c.as_ref().map(|c| c.1.clone())),
            [Some(None), Some(Some(vec![7])), None, None]
        );
        assert!(start.wrong_save("too small").contains(&format!("{id}.sav does not fit")));
        assert!(start.wrong_card(1, "odd").contains("port2.sav"));
    }

    #[test]
    fn a_save_that_cannot_be_read_is_an_error() {
        let folder = folder("unreadable");
        // A folder where the file should be cannot be read as one
        std::fs::create_dir_all(folder.join("cards/port1.sav")).unwrap();
        let start = Start::new(&[], &folder, None, Waker::none());
        let why = start.card(0).unwrap_err();
        assert!(why.starts_with("cannot read the player's save for port 1"), "{why}");
        assert!(start.asked().cards[0].is_none(), "it is never kept");
    }

    #[test]
    fn a_console_s_folder_is_one_plain_name_in_the_data_folder() {
        let folder = folder("own");
        let start = Start::new(&[], &folder, None, Waker::none());
        assert_eq!(start.folder("hdd").unwrap(), folder.join("hdd"));
        assert!(folder.join("hdd").is_dir());
        for wrong in ["", "..", ".", "a/b", "/abs"] {
            assert!(start.folder(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn turned_on_again_it_has_what_the_console_had_and_reads_no_file() {
        let now = Now { battery: Some(vec![5]), cards: [None, Some(vec![6]), None, None] };
        let start = Start::new(&[], Path::new("/nonexistent"), Some(now), Waker::none());
        assert_eq!(start.battery(b"x").unwrap(), Some(vec![5]));
        assert_eq!(start.card(1).unwrap(), Some(vec![6]));
        assert_eq!(start.card(0).unwrap(), None);
    }

    #[test]
    fn companion_files_resolve_memory_and_disk_and_block_traversal() {
        let dir = folder("companions");
        std::fs::write(dir.join("Game.msu"), b"S-MSU1").unwrap();
        let comp = CompanionFiles::from_dir(dir).with_memory(vec![(
            "tracks/game-1.pcm".into(),
            Arc::from(&b"MSU1\x00\x00\x00\x00"[..]),
        )]);
        assert_eq!(comp.read("game.msu").as_deref(), Some(&b"S-MSU1"[..]));
        assert_eq!(comp.read("GAME-1.PCM").as_deref(), Some(&b"MSU1\x00\x00\x00\x00"[..]));
        assert_eq!(comp.read("tracks/game-1.pcm").as_deref(), Some(&b"MSU1\x00\x00\x00\x00"[..]));
        assert!(comp.read("../secret").is_none());
        assert!(comp.read("/etc/passwd").is_none());
        assert_eq!(comp.find_by_ext("msu"), vec!["Game.msu"]);
        assert_eq!(comp.find_by_ext("pcm"), vec!["tracks/game-1.pcm"]);
    }

    #[test]
    fn a_companion_in_a_folder_is_opened_in_place_in_any_case_and_never_outside() {
        use std::io::Read;
        let dir = folder("companion-open");
        std::fs::create_dir_all(dir.join("Kinst")).unwrap();
        std::fs::write(dir.join("Kinst/KINST.chd"), b"MComprHD disk").unwrap();
        let comp = CompanionFiles::from_dir(dir.clone())
            .with_memory(vec![("other/disk.chd".into(), Arc::from(&b"in memory"[..]))]);
        let mut text = String::new();
        comp.open("kinst/kinst.chd").unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "MComprHD disk");
        text.clear();
        comp.open("Other/Disk.chd").unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "in memory");
        // A file in memory is found by its whole path, not by its name in another folder.
        assert!(comp.open("disk.chd").is_none());
        assert!(comp.open("kinst/missing.chd").is_none());
        assert!(comp.open("kinst").is_none());
        assert!(comp.open("Kinst").is_none());
        assert!(comp.open("../companion-open/Kinst/KINST.chd").is_none());
        assert!(comp.open(&dir.join("Kinst/KINST.chd").to_string_lossy()).is_none());
    }
}
