//! **A session: one game that is running,** with its saves, savestate slots, settings and
//! controls. It has no window, sound device or gamepad, and no menu: those are the host's, which
//! is the standalone app, a front end, the `--core` program or the C API's caller. **The
//! standalone app and every front end use this one,** so they cannot differ in what a save, a
//! slot or a setting is.
//!
//! What can be done with it from outside is [`crate::control`]'s calls, which a host answers with
//! a session and what it has of its own.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use forge_disc::Disc;
#[cfg(not(target_family = "wasm"))]
use forge_menu::SLOTS;
use forge_menu::Values;

#[cfg(not(target_family = "wasm"))]
use super::controls::Controls;
use super::settings::{self, OWN, SHAPE, Settings};
use super::start::{Asked, CompanionFiles, Now, Start};
use super::{
    Console, Core, DISCS, Emulator, Input, LoadDisc, LoadPath, LoadPaths, Opens, PLAYERS, Pace,
    Waker,
};
use crate::files::{self, Battery};
#[cfg(not(target_family = "wasm"))]
use crate::slots::Slots;

/// What the console is turned on with.
pub(crate) enum Game {
    File(Vec<u8>),
    /// It is opened each time.
    Disc(PathBuf, LoadDisc),
    /// An in-memory CHD disc image (for WebAssembly and other memory-only hosts).
    DiscBytes(Arc<[u8]>, LoadDisc),
    /// The console opens it, each time.
    Path(PathBuf, LoadPath),
    /// A core that was found when the program ran opens it, each time.
    Loaded(PathBuf, &'static dyn LoadPaths),
}

impl Game {
    #[cfg(test)]
    pub(crate) fn read(path: &Path, emulator: &Emulator, opens: Opens) -> Result<Self, String> {
        Self::read_named(path, emulator, opens).map(|(game, _)| game)
    }

    #[cfg(test)]
    pub(crate) fn read_named(
        path: &Path,
        emulator: &Emulator,
        opens: Opens,
    ) -> Result<(Self, String), String> {
        Self::read_named_with_companions(path, emulator, opens).map(|(g, n, _)| (g, n))
    }

    pub(crate) fn read_named_with_companions(
        path: &Path,
        emulator: &Emulator,
        opens: Opens,
    ) -> Result<(Self, String, files::CompanionList), String> {
        let end = path.extension().unwrap_or_default();
        let fallback = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match opens {
            Opens::Discs(load)
                if DISCS.iter().any(|disc| end.eq_ignore_ascii_case(disc))
                    || Disc::is_in_zip(path) =>
            {
                Ok((Self::Disc(path.into(), load), fallback, Vec::new()))
            }
            Opens::Loaded(core) if core.elsewhere() => {
                Ok((Self::Loaded(path.into(), core), fallback, Vec::new()))
            }
            Opens::Paths(_) | Opens::Loaded(_) => {
                if !emulator.files.iter().any(|kind| end.eq_ignore_ascii_case(kind)) {
                    let kinds = emulator.files.join(" or .");
                    return Err(format!("{} is not a .{kinds} file", path.display()));
                }
                forge_disc::opened::open_source(path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                Ok((
                    match opens {
                        Opens::Loaded(core) => Self::Loaded(path.into(), core),
                        Opens::Paths(load) => Self::Path(path.into(), load),
                        _ => unreachable!("only these two open games by their paths"),
                    },
                    fallback,
                    Vec::new(),
                ))
            }
            _ => {
                let (bytes, inner_name, zip_companions) =
                    files::read_game_named_with_companions(path, emulator.files)?;
                Ok((Self::File(bytes), inner_name, zip_companions))
            }
        }
    }

    pub(crate) fn turn_on(
        &self,
        emulator: &Emulator,
        start: &Start,
    ) -> Result<Box<dyn Console>, String> {
        match self {
            Self::File(game) => (emulator.load)(game, start),
            Self::Disc(path, load) => {
                let disc =
                    Disc::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                load(disc, start)
            }
            Self::DiscBytes(bytes, load) => {
                let disc = Disc::from_chd_bytes(Arc::clone(bytes))
                    .map_err(|e| format!("cannot read disc: {e}"))?;
                load(disc, start)
            }
            Self::Path(path, load) => load(path, start),
            Self::Loaded(path, core) => core.load(path, start),
        }
    }
}

/// Which of the saves that are kept as files it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    /// The game's own.
    Battery,
    /// The player's own for a port.
    Card(usize),
}

/// A save that is kept as a file.
pub(crate) struct Kept {
    pub(crate) which: Which,
    pub(crate) file: Battery,
    /// Last persisted console generation for O(1) dirty-skip checks, when tracked.
    pub(crate) last_gen: Option<u64>,
}

/// What a console has now of a save.
pub(crate) fn kept_now(console: &dyn Console, which: Which) -> Option<&[u8]> {
    match which {
        Which::Battery => console.battery(),
        Which::Card(port) => console.card(port),
    }
}

/// Optional monotonic generation counter for a save.
pub(crate) fn kept_generation(console: &dyn Console, which: Which) -> Option<u64> {
    match which {
        Which::Battery => console.battery_generation(),
        Which::Card(port) => console.card_generation(port),
    }
}

/// The saves that are kept for a console that was just turned on, with those that were kept
/// before it where it still has them. `save` is where its game's save is.
pub(crate) fn keep_saves(
    console: &mut dyn Console,
    asked: Asked,
    data_dir: &Path,
    save: PathBuf,
    mut before: Vec<Kept>,
) -> Result<Vec<Kept>, String> {
    let mut take = |which| {
        let at = before.iter().position(|kept| kept.which == which)?;
        Some(before.swap_remove(at).file)
    };
    let owns_saves = console.loads_own_saves();
    let mut kept = Vec::new();
    if let Some(now) = console.battery().map(<[u8]>::to_vec) {
        let file = match (take(Which::Battery), asked.battery) {
            (Some(file), _) => file,
            (None, Some((path, given))) => Battery::read_before(path, given.unwrap_or(now)),
            (None, None) if owns_saves => Battery::read_before(save, now),
            (None, None) => Battery::open(save, &now, |kept| console.load_battery(kept))?,
        };
        let last_gen = kept_generation(&*console, Which::Battery);
        kept.push(Kept { which: Which::Battery, file, last_gen });
    }
    for (port, asked) in asked.cards.into_iter().enumerate() {
        let Some(now) = console.card(port) else { continue };
        let which = Which::Card(port);
        let file = match (take(which), asked) {
            (Some(file), _) => file,
            (None, Some((path, given))) => {
                Battery::read_before(path, given.unwrap_or_else(|| now.to_vec()))
            }
            (None, None) if owns_saves => {
                Battery::read_before(super::start::card_path(data_dir, port), now.to_vec())
            }
            (None, None) => continue,
        };
        let last_gen = kept_generation(&*console, which);
        kept.push(Kept { which, file, last_gen });
    }
    Ok(kept)
}

/// Whose a setting is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// The console's own: its region, what is plugged into its ports and so on.
    Core,
    /// The host's, which has the window, the sound and the gamepads: fullscreen, the aspect
    /// ratio, VSync, the frame rate on screen, volume and rumble.
    App,
}

/// A setting as data, with its value now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingNow {
    /// Its place in the session's list, which [`Session::set`] takes.
    pub index: usize,
    /// Its id: its name in the settings file, such as `region`.
    pub id: &'static str,
    /// Its name for a player.
    pub name: &'static str,
    /// Whose it is.
    pub owner: Owner,
    /// What it can be.
    pub values: Values,
    /// What it is at first.
    pub default: i32,
    /// What it is now.
    pub value: i32,
    /// Whether a change is used only after a reset.
    pub at_reset: bool,
    /// Whether it is shown with the controls, as what is plugged into a port is.
    pub on_controls: bool,
}

/// What a change of a setting did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed {
    /// The setting, by its place in the list.
    pub index: usize,
    /// Its value now.
    pub value: i32,
    /// Whether it is used only after a reset.
    pub waits: bool,
}

/// A savestate slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotNow {
    /// Its number, from 0.
    pub slot: usize,
    /// When its state was saved, if it has one.
    pub saved: Option<SystemTime>,
    /// The file of its state.
    pub state: PathBuf,
    /// The file of its picture.
    pub picture: PathBuf,
}

/// A slot that the host has, where the session has no folder.
#[cfg(target_family = "wasm")]
#[derive(Clone, Debug)]
pub struct FarSlot {
    /// Its number, from 0.
    pub slot: usize,
    /// When its state was saved.
    pub saved: SystemTime,
    /// Its picture: the size, and four bytes for each dot.
    pub picture: Option<((u32, u32), Vec<u8>)>,
}

/// Where a session's files are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// The emulator's data folder.
    pub data: PathBuf,
    /// The game's own save, if it has one.
    pub save: Option<PathBuf>,
    /// The player's own saves for the ports, where the console keeps them.
    pub cards: Vec<PathBuf>,
    /// The folder of the game's savestates.
    pub states: PathBuf,
    /// The folder of screenshots.
    pub screenshots: PathBuf,
    /// The settings file, when the session keeps one.
    pub settings: Option<PathBuf>,
}

/// How a reset was done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetHow {
    /// The console's reset button.
    Button,
    /// It was turned off and on.
    Power,
}

/// Why a console could not be turned on again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NotOn {
    /// The old one goes on.
    Still(String),
    /// The old one was turned off first, and there is none now: the game has stopped.
    Gone(String),
}

/// **The settings as data,** the app's and the emulator's own, with these values and the
/// emulator's defaults ([`Emulator::own_screen`] changes the aspect's). Rumble is there only when
/// `rumbles`.
#[must_use]
pub fn describe(emulator: &Emulator, values: &[i32], rumbles: bool) -> Vec<SettingNow> {
    let own = emulator.settings;
    let rumble = settings::rumble(own);
    let defaults = settings::defaults(emulator);
    settings::all(own)
        .zip(defaults)
        .enumerate()
        .filter(|&(i, _)| i != rumble || rumbles)
        .map(|(index, (s, default))| SettingNow {
            index,
            id: s.name,
            name: s.label,
            owner: if (OWN..rumble).contains(&index) { Owner::Core } else { Owner::App },
            values: s.values,
            default,
            value: values.get(index).copied().unwrap_or(default),
            at_reset: s.at_reset,
            on_controls: s.on_controls,
        })
        .collect()
}

/// One game that is running.
pub struct Session {
    pub(crate) emulator: &'static Emulator,
    pub(crate) game: Game,
    /// The game's file, or the disc that was put in since.
    pub(crate) path: PathBuf,
    /// The file that it was opened with.
    opened: PathBuf,
    /// Whether another disc was put in since it was turned on.
    other_disc: bool,
    /// Filename (or inner archive entry name) passed to [`Start::game_name`].
    pub(crate) game_name: String,
    /// The game's discs, if it was opened by a playlist of them.
    pub(crate) discs: Vec<PathBuf>,
    /// Companion files available alongside the game (persisted across power-cycle resets).
    pub(crate) companions: CompanionFiles,
    pub(crate) console: Box<dyn Console>,
    /// The game's name.
    pub(crate) name: String,
    /// The game's id.
    pub(crate) id: String,
    pub(crate) data_dir: PathBuf,
    /// The game's save, and the player's own for the ports.
    pub(crate) kept: Vec<Kept>,
    /// Whether this session was opened from bytes in memory (no files on disk).
    pub(crate) in_memory: bool,
    /// FNV-1a hash of the last battery RAM snapshot seen by the host (for [`Session::own_save_dirty`]).
    battery_hash: Option<u64>,
    /// FNV-1a hash of each port's memory card / Controller Pak snapshot (for [`Session::card_dirty`]).
    card_hashes: [Option<u64>; PLAYERS],
    #[cfg(not(target_family = "wasm"))]
    pub(crate) slots: Slots,
    /// What the host has in the slots, as there is no folder of them here.
    #[cfg(target_family = "wasm")]
    far_slots: Vec<FarSlot>,
    /// What is used now, and what the file has: the command line changes only the first.
    pub(crate) settings: Settings,
    pub(crate) saved: Settings,
    /// Whether the settings and controls are kept in the data folder's files.
    pub(crate) files: bool,
    /// The console's own settings when it was turned on.
    pub(crate) turned_on_with: Vec<i32>,
    #[cfg(not(target_family = "wasm"))]
    pub(crate) controls: Controls,
    /// How the console keeps time.
    pub(crate) pace: Pace,
    /// The console's buttons that say how far they are pressed.
    pub(crate) analog: &'static [usize],
    /// Whether the console's controllers rumble.
    pub(crate) rumbles: bool,
    /// What a console that runs by itself is turned on with.
    pub(crate) waker: Waker,
    /// Which players the console was told are plugged in.
    pub(crate) plugged: [bool; PLAYERS],
    /// Why the game stopped, if it did. No frames are run then.
    pub(crate) stopped: Option<String>,
    /// Optional mobile touch controller layout supplied or updated by a front end.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) touch_override: Option<crate::touch_controls::TouchLayout>,
}

impl Session {
    /// **Opens a game in a core,** with its saves in `data_dir`. With `files`, the settings and
    /// controls are read from that folder's files and kept there, as the standalone app keeps
    /// them; without, they start at their defaults. `settings` are values for this run, by their
    /// places in the list ([`Session::settings`]), that are used before the console is turned on.
    ///
    /// # Errors
    /// The game cannot be read or the console cannot be turned on, in words for the player.
    pub fn open(
        core: Core,
        path: &Path,
        data_dir: &Path,
        files: bool,
        settings: &[(usize, i32)],
        waker: Waker,
    ) -> Result<Self, String> {
        // The player's files in the folders of settings of files
        let emulator = settings::find_files(core.emulator, data_dir);
        let core = Core { emulator, ..core };
        let (game, game_name, zip_companions) =
            Game::read_named_with_companions(path, emulator, core.opens)?;
        let discs = match path.extension().is_some_and(|end| end.eq_ignore_ascii_case("m3u")) {
            true => forge_disc::playlist(path).unwrap_or_default(),
            false => Vec::new(),
        };
        let companions = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(dir) => CompanionFiles::from_dir(dir.to_path_buf()).with_memory(zip_companions),
            None => CompanionFiles::from_memory(zip_companions),
        };
        let text = if files {
            std::fs::read_to_string(data_dir.join("settings.txt")).unwrap_or_default()
        } else {
            String::new()
        };
        let mut saved = Settings::read(emulator, &text);
        let pre_id = match &game {
            Game::File(bytes) if files => {
                let id = files::game_id(bytes);
                let game_text =
                    std::fs::read_to_string(data_dir.join("games").join(format!("{id}.txt")))
                        .unwrap_or_default();
                saved.read_game(emulator.settings, &game_text);
                Some(id)
            }
            _ => None,
        };
        // What is given is for this run only.
        let mut now = saved.clone();
        for &(setting, value) in settings {
            if let Some(slot) = now.0.get_mut(setting) {
                *slot = value;
            }
        }
        let start = Start::new(now.own(emulator.settings), data_dir, None, waker.clone())
            .with_settings(emulator.settings)
            .with_game_name(game_name.clone())
            .with_companions(companions.clone());
        let mut console = game.turn_on(emulator, &start)?;
        let pace = console.pace();
        if pace == Pace::Own {
            // A console that runs by itself is shown in its own shape, which changes with its
            // video mode, unless the player chose another. VSync stays off, as for every
            // console: with it, a window that is hidden on Wayland gets no frames back, and the
            // app would wait there.
            let name = settings::all(emulator.settings).nth(SHAPE).map(|s| s.name);
            let given = settings.iter().any(|&(setting, _)| setting == SHAPE);
            if !given && !settings::named(&text).any(|named| Some(named) == name) {
                saved.0[SHAPE] = settings::CONSOLE_SHAPE;
                now.0[SHAPE] = settings::CONSOLE_SHAPE;
            }
        }
        let id = console.game_id().unwrap_or_else(|| files::game_id(&console.data()));
        if files && pre_id.as_deref() != Some(id.as_str()) {
            let game_text =
                std::fs::read_to_string(data_dir.join("games").join(format!("{id}.txt")))
                    .unwrap_or_default();
            if !game_text.is_empty() {
                saved.read_game(emulator.settings, &game_text);
                for (i, s) in emulator.settings.iter().enumerate() {
                    if s.per_game {
                        let idx = OWN + i;
                        let overridden = settings.iter().any(|&(k, _)| k == idx);
                        if !overridden && now.0[idx] != saved.0[idx] {
                            now.0[idx] = saved.0[idx];
                            if !s.at_reset {
                                console.set(i, now.0[idx]);
                            }
                        }
                    }
                }
            }
        }
        let save = data_dir.join("saves").join(format!("{id}.sav"));
        let asked = start.asked();
        if let Some((at, _)) = &asked.battery
            && *at != save
        {
            log::warn!(target: "app", "the console asked for the save of other data than its own");
        }
        let kept = keep_saves(&mut *console, asked, data_dir, save, Vec::new())?;
        let analog = console.analog();
        #[cfg(not(target_family = "wasm"))]
        let controls = {
            let defaults = Controls::new(emulator.name, emulator.buttons, console.axes());
            let controls = if files {
                let at = data_dir.join("controls.txt");
                if !at.exists()
                    && let Err(e) = files::replace(&at, defaults.write().as_bytes())
                {
                    log::warn!(target: "app", "cannot write {}: {e}", at.display());
                }
                let text = std::fs::read_to_string(&at).unwrap_or_default();
                defaults.read(&text).map_err(|e| format!("{}, {e}", at.display()))?
            } else {
                defaults
            };
            controls.with_analog(analog)
        };
        let rumbles = console.rumbles();
        if rumbles {
            console.set_rumble(now.is_on(settings::rumble(emulator.settings)));
        }
        let stem = || path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = console.title().unwrap_or_else(stem);
        let battery_hash = console.battery().or_else(|| console.card(0)).map(fnv1a);
        let card_hashes = std::array::from_fn(|port| console.card(port).map(fnv1a));
        let mut session = Self {
            emulator,
            game,
            path: path.to_owned(),
            opened: path.to_owned(),
            other_disc: false,
            discs,
            game_name,
            companions,
            name,
            #[cfg(not(target_family = "wasm"))]
            slots: Slots::new(data_dir, emulator.name, &id),
            id,
            data_dir: data_dir.to_owned(),
            console,
            #[cfg(target_family = "wasm")]
            far_slots: Vec::new(),
            kept,
            in_memory: false,
            battery_hash,
            card_hashes,
            turned_on_with: now.own(emulator.settings).to_vec(),
            settings: now,
            saved,
            files,
            #[cfg(not(target_family = "wasm"))]
            controls,
            pace,
            analog,
            rumbles,
            waker,
            plugged: [false; PLAYERS],
            stopped: None,
            #[cfg(not(target_family = "wasm"))]
            touch_override: None,
        };
        session.plug([true, false, false, false], true);
        log::info!(target: "core", "running '{}' ({})", session.name, session.short_id());
        Ok(session)
    }

    /// **Opens a game from bytes in memory,** without reading or writing any files on disk (for
    /// WebAssembly and other sandboxed hosts). Bare ROMs, `.zip` archives (both single-ROM zips
    /// unpacked by forge and core-handled multi-file `.zip` sets), and `.chd` disc images (for
    /// [`Opens::Discs`] cores) are supported with zero host imports.
    /// Battery saves stay in memory and are read/written through [`Session::battery`],
    /// [`Session::load_battery`] and [`Session::battery_dirty`].
    ///
    /// # Errors
    /// The game cannot be read or the console cannot be turned on, in words for the player.
    pub fn open_bytes(
        core: Core,
        bytes: &[u8],
        name: &str,
        settings: &[(usize, i32)],
    ) -> Result<Self, String> {
        Self::open_bytes_with_companions(core, bytes, name, settings, CompanionFiles::empty())
    }

    /// Like [`Session::open_bytes`], also attaching host-mounted [`CompanionFiles`] (such as
    /// WebAssembly `emuforge_mount_file` mounts for MSU-1, MD+, HDNes packs, palettes, or
    /// overlays). Any sibling entries inside a `.zip` passed as `bytes` are automatically
    /// attached as well.
    ///
    /// # Errors
    /// The game cannot be read or the console cannot be turned on, in words for the player.
    pub fn open_bytes_with_companions(
        core: Core,
        bytes: &[u8],
        name: &str,
        settings: &[(usize, i32)],
        companions: CompanionFiles,
    ) -> Result<Self, String> {
        if matches!(core.opens, Opens::Loaded(_)) {
            return Err("this core opens games by path and cannot open from bytes in memory".into());
        }
        let emulator = core.emulator;
        let (game, game_name, zip_companions) = if Disc::is_chd_bytes(bytes) {
            let Opens::Discs(load) = core.opens else {
                return Err("this core does not open disc images".into());
            };
            if bytes.len() as u64 > files::LARGEST_DISC {
                return Err("it is too large for a disc image".into());
            }
            (Game::DiscBytes(Arc::from(bytes), load), name.to_owned(), Vec::new())
        } else {
            let (rom, inner_name) = files::read_game_bytes_named(bytes, emulator.files, name)?;
            let zip_companions = files::read_zip_companions(bytes, &inner_name);
            (Game::File(rom), inner_name, zip_companions)
        };
        let companions = companions.with_memory(zip_companions);
        Self::open_in_memory(emulator, game, Path::new(name), game_name, settings, companions)
    }

    /// **Opens a game from files that the host reads** ([`forge_disc::opened::provide_sources`]),
    /// without any on disk: a disc's are read as they are needed. `path` is under what was
    /// provided. What the game keeps stays in memory, as with [`Session::open_bytes`].
    ///
    /// # Errors
    /// As [`Session::open_bytes`].
    pub fn open_files(
        core: Core,
        path: &Path,
        settings: &[(usize, i32)],
        companions: CompanionFiles,
    ) -> Result<Self, String> {
        let end = path.extension().unwrap_or_default();
        let is_disc = DISCS.iter().any(|disc| end.eq_ignore_ascii_case(disc));
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if let Opens::Paths(load) = core.opens {
            let game = Game::Path(path.to_owned(), load);
            return Self::open_in_memory(core.emulator, game, path, name, settings, companions);
        }
        let Opens::Discs(load) = core.opens else {
            return Self::open_whole(core, path, &name, settings, companions);
        };
        if !is_disc && !Disc::is_in_zip(path) {
            return Self::open_whole(core, path, &name, settings, companions);
        }
        let game = Game::Disc(path.to_owned(), load);
        let mut session =
            Self::open_in_memory(core.emulator, game, path, name, settings, companions)?;
        if end.eq_ignore_ascii_case("m3u") {
            session.discs = forge_disc::playlist(path).unwrap_or_default();
        }
        Ok(session)
    }

    fn open_whole(
        core: Core,
        path: &Path,
        name: &str,
        settings: &[(usize, i32)],
        companions: CompanionFiles,
    ) -> Result<Self, String> {
        let mut bytes = Vec::new();
        forge_disc::opened::open_source(path)
            .and_then(|file| Read::take(file, files::LARGEST).read_to_end(&mut bytes))
            .map_err(|e| format!("cannot read {name}: {e}"))?;
        Self::open_bytes_with_companions(core, &bytes, name, settings, companions)
    }

    fn open_in_memory(
        emulator: &'static Emulator,
        game: Game,
        path: &Path,
        game_name: String,
        settings: &[(usize, i32)],
        companions: CompanionFiles,
    ) -> Result<Self, String> {
        let saved = Settings::read(emulator, "");
        let mut now = saved.clone();
        for &(setting, value) in settings {
            if let Some(slot) = now.0.get_mut(setting) {
                *slot = value;
            }
        }
        let nowhere = PathBuf::new();
        let start =
            Start::new(now.own(emulator.settings), &nowhere, Some(Now::default()), Waker::none())
                .with_settings(emulator.settings)
                .with_game_name(game_name.clone())
                .with_companions(companions.clone());
        let mut console = game.turn_on(emulator, &start)?;
        let pace = console.pace();
        let id = console.game_id().unwrap_or_else(|| files::game_id(&console.data()));
        let analog = console.analog();
        #[cfg(not(target_family = "wasm"))]
        let controls =
            Controls::new(emulator.name, emulator.buttons, console.axes()).with_analog(analog);
        let rumbles = console.rumbles();
        if rumbles {
            console.set_rumble(now.is_on(settings::rumble(emulator.settings)));
        }
        let title = console.title().unwrap_or_else(|| {
            path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
        });
        let battery_hash = console.battery().or_else(|| console.card(0)).map(fnv1a);
        let card_hashes = std::array::from_fn(|port| console.card(port).map(fnv1a));
        let mut session = Self {
            emulator,
            game,
            path: path.to_owned(),
            opened: path.to_owned(),
            other_disc: false,
            discs: Vec::new(),
            game_name,
            companions,
            name: title,
            #[cfg(not(target_family = "wasm"))]
            slots: Slots::new(&nowhere, emulator.name, &id),
            #[cfg(target_family = "wasm")]
            far_slots: Vec::new(),
            id,
            data_dir: nowhere,
            console,
            kept: Vec::new(),
            in_memory: true,
            battery_hash,
            card_hashes,
            turned_on_with: now.own(emulator.settings).to_vec(),
            settings: now,
            saved,
            files: false,
            #[cfg(not(target_family = "wasm"))]
            controls,
            pace,
            analog,
            rumbles,
            waker: Waker::none(),
            plugged: [false; PLAYERS],
            stopped: None,
            #[cfg(not(target_family = "wasm"))]
            touch_override: None,
        };
        session.plug([true, false, false, false], true);
        log::info!(target: "core", "running '{}' ({})", session.name, session.short_id());
        Ok(session)
    }

    /// The game's battery-backed save RAM right now, if the cartridge has one.
    #[must_use]
    pub fn battery(&self) -> Option<&[u8]> {
        self.console.battery()
    }

    /// Loads battery-backed save RAM into the running console and resets the dirty flag.
    pub fn load_battery(&mut self, data: &[u8]) -> bool {
        let ok = self.console.load_battery(data);
        if ok {
            self.battery_hash = self.console.battery().map(fnv1a);
        }
        ok
    }

    /// **What the game keeps by itself,** for a host that keeps it: its battery, or on a console
    /// whose games keep nothing themselves, the memory card in the first port.
    #[must_use]
    pub fn own_save(&self) -> Option<&[u8]> {
        self.console.battery().or_else(|| self.console.card(0))
    }

    /// Plays on from such a save, as it was kept before. Cores that read their battery or memory
    /// card via [`Start`] at power-on are restarted with the supplied bytes: give it before the
    /// game goes on.
    pub fn load_own_save(&mut self, data: &[u8]) -> bool {
        if self.console.battery().is_some() {
            if self.load_battery(data) {
                return true;
            }
            let on = self.turn_on_with(|now| now.battery = Some(data.to_vec())).is_ok();
            if on {
                self.battery_hash = self.own_save().map(fnv1a);
            }
            return on;
        }
        if self.load_battery(data) {
            return true;
        }
        // Consoles whose memory card returns `None` until dirty (such as `ps1emu`) still accept
        // port 0 card bytes through `Start::card(0)` at power-on.
        self.load_card(0, data)
    }

    /// Whether [`Session::own_save`] changed since the last check or load, which this is one of.
    pub fn own_save_dirty(&mut self) -> bool {
        let Some(now) = self.own_save() else {
            return false;
        };
        let hash = fnv1a(now);
        let changed = self.battery_hash != Some(hash);
        self.battery_hash = Some(hash);
        changed
    }

    /// The player's memory card / Controller Pak save data for `port` (`0..PLAYERS`), if present.
    #[must_use]
    pub fn card(&self, port: usize) -> Option<&[u8]> {
        (port < PLAYERS).then(|| self.console.card(port)).flatten()
    }

    /// Loads memory card / Controller Pak bytes into `port` (`0..PLAYERS`), restarting the
    /// console with that port's card populated via [`Start::card`]. Returns `true` only if the
    /// console restarted cleanly and exposes the loaded card on `port`.
    pub fn load_card(&mut self, port: usize, data: &[u8]) -> bool {
        if port >= PLAYERS {
            return false;
        }
        let on = self.turn_on_with(|now| now.cards[port] = Some(data.to_vec())).is_ok();
        let accepted = on && self.console.card(port).is_some();
        if accepted {
            self.card_hashes[port] = self.console.card(port).map(fnv1a);
            if port == 0 && self.console.battery().is_none() {
                self.battery_hash = self.card_hashes[0];
            }
        }
        accepted
    }

    /// Whether [`Session::card`] for `port` changed since the last check or load.
    pub fn card_dirty(&mut self, port: usize) -> bool {
        if port >= PLAYERS {
            return false;
        }
        let Some(now) = self.console.card(port) else {
            return false;
        };
        let hash = fnv1a(now);
        let changed = self.card_hashes[port] != Some(hash);
        self.card_hashes[port] = Some(hash);
        changed
    }

    /// What the emulator is.
    #[must_use]
    pub fn emulator(&self) -> &'static Emulator {
        self.emulator
    }

    /// The game's name.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.name
    }

    /// The game's id: the SHA-1 of its data or a console's canonical game id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Up to 8 bytes of [`Session::id`] on a valid UTF-8 boundary, safe for short canonical ids
    /// (such as 6-character GameCube disc ids like `"gm4e01"`).
    #[must_use]
    pub fn short_id(&self) -> &str {
        let mut end = self.id.len().min(8);
        while end > 0 && !self.id.is_char_boundary(end) {
            end -= 1;
        }
        &self.id[..end]
    }

    /// The discs of a game that was opened by a playlist (`.m3u`), or nothing.
    #[must_use]
    pub fn discs(&self) -> &[PathBuf] {
        &self.discs
    }

    /// Whether another disc can be put in while the game runs.
    #[must_use]
    pub fn changes_discs(&self) -> bool {
        self.console.changes_discs()
    }

    /// **Puts another disc in** ([`Console::insert_disc`]). The session has that disc's id from now
    /// on, so that a state is loaded with the disc that it was made with. The game's saves stay
    /// those that it was opened with, and turned off and on again it starts as it was opened.
    ///
    /// # Errors
    /// Why not, in words for the player. Nothing changed then.
    pub fn insert_disc(&mut self, path: &Path) -> Result<(), String> {
        self.console.insert_disc_at(path)?;
        let stem = || path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        self.name = self.console.title().unwrap_or_else(stem);
        self.disc_is(path.to_owned());
        self.other_disc = true;
        Ok(())
    }

    /// The same, for an image in memory (a `.chd`).
    ///
    /// # Errors
    /// As [`Session::insert_disc`].
    pub fn insert_disc_bytes(&mut self, disc: Vec<u8>) -> Result<(), String> {
        if !self.changes_discs() {
            return Err("this console does not change discs".into());
        }
        self.console.insert_disc(Disc::from_chd_bytes(disc)?)?;
        self.disc_is(self.path.clone());
        self.other_disc = true;
        Ok(())
    }

    /// The console's disc is this one now.
    fn disc_is(&mut self, path: PathBuf) {
        self.path = path;
        let console = &self.console;
        self.id = console.game_id().unwrap_or_else(|| files::game_id(&console.data()));
        #[cfg(not(target_family = "wasm"))]
        {
            self.slots = Slots::new(&self.data_dir, self.emulator.name, &self.id);
        }
        log::info!(target: "core", "its disc is {}", self.short_id());
    }

    /// The game's file, or the disc that was put in since.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Why the game stopped with an error, if it did.
    #[must_use]
    pub fn stopped(&self) -> Option<&str> {
        self.stopped.as_deref()
    }

    /// The console, for what the session does not do itself, such as its picture and sound.
    pub fn console(&mut self) -> &mut dyn Console {
        &mut *self.console
    }

    /// Immutable reference to the running console (for zero-copy reads such as sound, rumble,
    /// and save RAM).
    #[must_use]
    pub fn console_ref(&self) -> &dyn Console {
        &*self.console
    }

    /// Re-runs the console's hardware reset button (if it has one) without power-cycling.
    pub fn reset_button(&mut self) -> bool {
        self.press_reset()
    }

    /// Turns the console off and on again (power cycle), preserving saves and applying reset settings.
    ///
    /// # Errors
    /// Why the console could not be restarted.
    pub fn power_cycle(&mut self) -> Result<(), String> {
        match self.turn_on_again() {
            Ok(()) => Ok(()),
            Err(NotOn::Still(why) | NotOn::Gone(why)) => Err(why),
        }
    }

    /// Loads a raw savestate with optional sidecar files directory, preserving battery backups.
    ///
    /// # Errors
    /// Why the savestate could not be loaded.
    pub fn load_raw_state(&mut self, state: &[u8], files: Option<&Path>) -> Result<bool, String> {
        self.go_on_from(state, files)
    }

    /// Marks the game as stopped with an error.
    pub fn stop_with(&mut self, why: String) {
        self.stop(why);
    }

    /// Clears the stopped error state after a successful state load or reset.
    pub fn clear_stopped(&mut self) {
        self.stopped = None;
    }

    /// The console's buttons that report analog pressure (indices into `Emulator::buttons`).
    #[must_use]
    pub fn analog(&self) -> &'static [usize] {
        self.analog
    }

    /// Whether the console's controllers support rumble.
    #[must_use]
    pub fn rumbles(&self) -> bool {
        self.rumbles
    }

    /// How the console keeps time.
    #[must_use]
    pub fn pace(&self) -> Pace {
        self.pace
    }

    /// Runs one frame with what each player holds. An error stops the game: no frames run until
    /// a state is loaded or it is turned on again.
    ///
    /// # Errors
    /// Why the game stopped, in words for the player.
    pub fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        if let Some(why) = &self.stopped {
            return Err(why.clone());
        }
        self.console.step(input).inspect_err(|why| self.stop(why.clone()))
    }

    /// The game has stopped with an error.
    pub(crate) fn stop(&mut self, why: String) {
        log::error!(target: "core", "the game stopped: {why}");
        self.stopped = Some(why);
    }

    /// Tells the console which players are plugged in: all of them, or what changed.
    pub fn plug(&mut self, now: [bool; PLAYERS], all: bool) {
        let mut now = now;
        // The first player is always plugged in, as the keyboard is that one's.
        now[0] = true;
        for (player, (&now, before)) in now.iter().zip(self.plugged).enumerate() {
            if all || now != before {
                self.console.plug(player, now);
            }
        }
        self.plugged = now;
    }

    /// Writes the saves that have changed, synchronously flushing any pending background writes.
    pub fn keep_saves(&mut self) {
        for kept in &mut self.kept {
            kept.file.flush();
            if kept.file.needs_retry() {
                kept.last_gen = None;
            }
            let gen_now = kept_generation(&*self.console, kept.which);
            if gen_now.is_some() && gen_now == kept.last_gen {
                continue;
            }
            if let Some(now) = kept_now(&*self.console, kept.which) {
                kept.file.keep(now);
                kept.last_gen = if kept.file.needs_retry() { None } else { gen_now };
            }
        }
    }

    /// Writes the saves that have changed on a background thread during periodic gameplay ticks,
    /// skipping unchanged buffers via generation counters and avoiding disk I/O stalls on the UI
    /// thread.
    pub fn keep_saves_async(&mut self) {
        for kept in &mut self.kept {
            kept.file.poll();
            if kept.file.needs_retry() {
                kept.last_gen = None;
            }
            let gen_now = kept_generation(&*self.console, kept.which);
            if gen_now.is_some() && gen_now == kept.last_gen {
                continue;
            }
            if let Some(now) = kept_now(&*self.console, kept.which)
                && kept.file.keep_async(now)
            {
                kept.last_gen = if kept.file.needs_retry() { None } else { gen_now };
            }
        }
    }

    /// **Every setting that applies to this game,** the app's and the console's own, with its value
    /// now. Rumble is there only for a console that rumbles, and a console's own settings only when
    /// [`Console::shows_setting`] says so.
    #[must_use]
    pub fn settings(&self) -> Vec<SettingNow> {
        let rumble = settings::rumble(self.emulator.settings);
        describe(self.emulator, &self.settings.0, self.rumbles)
            .into_iter()
            .filter(|s| {
                !(OWN..rumble).contains(&s.index) || self.console.shows_setting(s.index - OWN)
            })
            .map(|mut s| {
                // As it is opened: a console that runs by itself starts in its own shape.
                if s.index == SHAPE && self.console.pace() == Pace::Own {
                    s.default = settings::CONSOLE_SHAPE;
                }
                s
            })
            .collect()
    }

    /// A setting's value now.
    #[must_use]
    pub fn value(&self, setting: usize) -> i32 {
        self.settings.0.get(setting).copied().unwrap_or_default()
    }

    /// **Changes a setting,** and keeps it in the settings file when the session has one. What
    /// it excludes goes off first, so that the console never has both. The console is told of
    /// its own at once, unless they wait for a reset. The app's are the host's to use: it is
    /// told by what this gives, with each setting that changed, in order.
    pub fn set(&mut self, setting: usize, value: i32) -> Vec<Changed> {
        let mut changed = Vec::new();
        if setting >= self.settings.0.len() {
            return changed;
        }
        if value != 0 {
            for other in settings::excluded(self.emulator.settings, setting) {
                if self.settings.0[other] != 0 {
                    changed.extend(self.set(other, 0));
                }
            }
        }
        self.settings.0[setting] = value;
        let own = self.emulator.settings;
        let rumble = settings::rumble(own);
        let mut waits = false;
        if setting == rumble {
            self.console.set_rumble(value != 0);
        } else if (OWN..rumble).contains(&setting) {
            waits = own[setting - OWN].at_reset;
            if !waits {
                self.console.set(setting - OWN, value);
            }
        }
        if self.saved.0[setting] != value {
            self.saved.0[setting] = value;
            if self.files {
                let is_per_game = (OWN..rumble).contains(&setting) && own[setting - OWN].per_game;
                if is_per_game {
                    let text = self.saved.write_game(own);
                    self.keep_file(&format!("games/{}.txt", self.id), &text);
                } else {
                    let text = self.saved.write(own, self.rumbles);
                    self.keep_file("settings.txt", &text);
                }
            }
        }
        changed.push(Changed { index: setting, value, waits });
        changed
    }

    /// Writes one of the session's own files.
    pub(crate) fn keep_file(&self, name: &str, text: &str) {
        if let Err(e) = files::replace(&self.data_dir.join(name), text.as_bytes()) {
            log::warn!(target: "app", "cannot write {name}: {e}");
        }
    }

    /// The controls changed: they are kept, when the session keeps its files.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn keep_controls(&self) {
        if self.files {
            self.keep_file("controls.txt", &self.controls.write());
        }
    }

    /// The controls: each of the console's buttons, and what it is on a gamepad and on the
    /// keyboard.
    #[must_use]
    pub fn controls(&self) -> Vec<forge_menu::Control> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.controls.shown()
        }
        #[cfg(target_family = "wasm")]
        {
            self.emulator
                .buttons
                .iter()
                .map(|b| forge_menu::Control {
                    name: b.name.to_owned(),
                    is: [b.pad.to_owned(), String::new()],
                })
                .collect()
        }
    }

    /// Puts every control back to its default.
    pub fn default_controls(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        {
            let emulator = self.emulator;
            self.controls = Controls::new(emulator.name, emulator.buttons, self.console.axes())
                .with_analog(self.analog);
            self.keep_controls();
        }
    }

    /// Rebinds one console control's gamepad source by canonical pad name and persists
    /// `controls.txt`. Returns `true` if `pad_name` was recognized.
    pub fn rebind_pad_name(&mut self, control: usize, pad_name: &str) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            if self.controls.set_pad_name(control, pad_name) {
                self.keep_controls();
                return true;
            }
            false
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (control, pad_name);
            false
        }
    }

    /// Rebinds one console control's keyboard key by canonical key name and persists
    /// `controls.txt`. Returns `true` if `key_name` was recognized.
    pub fn rebind_key_name(&mut self, control: usize, key_name: &str) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            if self.controls.set_key_name(control, key_name) {
                self.keep_controls();
                return true;
            }
            false
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (control, key_name);
            false
        }
    }

    /// Re-reads `controls.txt` from the session's data folder and applies it live.
    pub fn reload_controls(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        {
            let emulator = self.emulator;
            let defaults = Controls::new(emulator.name, emulator.buttons, self.console.axes())
                .with_analog(self.analog);
            let path = self.data_dir.join("controls.txt");
            self.controls = match std::fs::read_to_string(&path) {
                Ok(text) => defaults.clone().read(&text).unwrap_or(defaults),
                Err(_) => defaults,
            };
        }
    }

    /// Parses `controls.txt`-formatted `text` onto the console's defaults and applies it live
    /// without touching `controls.txt` on disk. Passing an empty string restores defaults.
    pub fn set_controls_text(&mut self, text: &str) {
        #[cfg(not(target_family = "wasm"))]
        {
            let emulator = self.emulator;
            let defaults = Controls::new(emulator.name, emulator.buttons, self.console.axes())
                .with_analog(self.analog);
            self.controls = if text.trim().is_empty() {
                defaults
            } else {
                defaults.clone().read(text).unwrap_or(defaults)
            };
        }
        #[cfg(target_family = "wasm")]
        let _ = text;
    }

    /// Replaces the active mobile touch controller layout for this session (or clears the
    /// override to fall back to `<data_dir>/touch/<system>.txt`).
    #[cfg(not(target_family = "wasm"))]
    pub fn set_touch_layout(&mut self, layout: Option<crate::touch_controls::TouchLayout>) {
        self.touch_override = layout;
    }

    /// Deletes a savestate slot (state, picture, and orphaned sidecar files).
    ///
    /// # Errors
    /// The slot number is out of range or a file could not be removed.
    #[cfg(not(target_family = "wasm"))]
    pub fn delete_slot(&mut self, slot: usize) -> Result<(), String> {
        if slot >= SLOTS {
            return Err(format!("there is no slot {slot}"));
        }
        self.slots.delete(slot).map_err(|e| e.to_string())
    }

    /// Replaces the running console's battery-backed save RAM with `data` and persists it.
    ///
    /// # Errors
    /// The console rejected the save data (for example, wrong size or no battery RAM).
    pub fn import_save_data(&mut self, data: &[u8]) -> Result<(), String> {
        if !self.load_battery(data) {
            return Err(
                "this console did not accept the save data (check size or save format)".into()
            );
        }
        for kept in &mut self.kept {
            kept.last_gen = None;
        }
        self.keep_saves();
        Ok(())
    }

    /// Whether a setting that the console cannot change while it runs has another value now.
    #[must_use]
    pub fn waits_for_reset(&self) -> bool {
        let own = self.settings.own(self.emulator.settings);
        let changed = own.iter().zip(&self.turned_on_with).map(|(now, then)| now != then);
        let mut settings = self.emulator.settings.iter().zip(changed);
        settings.any(|(setting, changed)| setting.at_reset && changed)
    }

    /// Whether a reset turns the console off and on: after an error, while a setting waits for
    /// one, or when the console has no reset button. Otherwise the button is pressed now.
    pub(crate) fn press_reset(&mut self) -> bool {
        self.stopped.is_none() && !self.waits_for_reset() && self.console.reset()
    }

    /// **Turns the console off and on.** What it keeps stays, and the settings that waited are
    /// used. A console that runs by itself is turned off first, as it can be on only once.
    pub(crate) fn turn_on_again(&mut self) -> Result<(), NotOn> {
        self.turn_on_with(|_| {})
    }

    /// The same, with what `change` does to what the console has in it.
    fn turn_on_with(&mut self, change: impl FnOnce(&mut Now)) -> Result<(), NotOn> {
        self.keep_saves();
        let mut now = Now {
            battery: self.console.battery().map(<[u8]>::to_vec),
            cards: std::array::from_fn(|port| self.console.card(port).map(<[u8]>::to_vec)),
        };
        change(&mut now);
        let own = self.settings.own(self.emulator.settings).to_vec();
        let start = Start::new(&own, &self.data_dir, Some(now.clone()), self.waker.clone())
            .with_settings(self.emulator.settings)
            .with_game_name(self.game_name.clone())
            .with_companions(self.companions.clone());
        // A console that runs by itself can be on only once.
        let off = self.pace == Pace::Own;
        if off {
            self.console.turn_off();
        }
        let mut console = match self.game.turn_on(self.emulator, &start) {
            Ok(console) => console,
            Err(e) if off => {
                let why = format!("it cannot be turned on again: {e}");
                self.stop(why.clone());
                return Err(NotOn::Gone(why));
            }
            Err(e) => return Err(NotOn::Still(e)),
        };
        // It has the disc again that it was opened with.
        let id = match self.other_disc {
            true => console.game_id().unwrap_or_else(|| files::game_id(&console.data())),
            false => self.id.clone(),
        };
        let asked = start.asked();
        if asked.battery.is_none()
            && !console.loads_own_saves()
            && let Some(kept) = &now.battery
        {
            console.load_battery(kept);
        }
        if !self.in_memory {
            let save = self.data_dir.join("saves").join(format!("{id}.sav"));
            let before = std::mem::take(&mut self.kept);
            self.kept = match keep_saves(&mut *console, asked, &self.data_dir, save, before) {
                Ok(kept) => kept,
                Err(e) => return Err(NotOn::Still(e)),
            };
        }
        // The old console stops before the new one has the window and the sound.
        drop(std::mem::replace(&mut self.console, console));
        if std::mem::take(&mut self.other_disc) {
            self.disc_is(self.opened.clone());
        }
        self.turned_on_with = own;
        self.pace = self.console.pace();
        self.analog = self.console.analog();
        #[cfg(not(target_family = "wasm"))]
        {
            self.controls = self.controls.clone().with_analog(self.analog);
        }
        if let Some(title) = self.console.title() {
            self.name = title;
        }
        self.rumbles = self.console.rumbles();
        if self.rumbles {
            let on = self.settings.is_on(settings::rumble(self.emulator.settings));
            self.console.set_rumble(on);
        }
        self.stopped = None;
        self.plug(self.plugged, true);
        Ok(())
    }

    /// **Saves the state in a slot,** with the picture that is shown (its size, and four bytes
    /// for each dot).
    ///
    /// # Errors
    /// Why it was not saved, in words for the player. The slot is as it was then.
    #[cfg(not(target_family = "wasm"))]
    pub fn save_slot(&mut self, slot: usize, picture: ((u32, u32), &[u8])) -> Result<(), String> {
        if slot >= SLOTS {
            return Err(format!("there is no slot {slot}"));
        }
        let state = match (&self.stopped, self.slots.files()) {
            (Some(_), _) => Err("the game has stopped".to_owned()),
            (None, Err(e)) => Err(format!("there is no folder for its files: {e}")),
            (None, Ok(files)) => self.console.save_into(&files),
        };
        let (size, rgba) = shape_picture(
            picture.0,
            picture.1,
            self.settings
                .shape_for(self.console.square(), self.console.preferred_shape())
                .unwrap_or_else(|| self.console.square()),
        );
        let saved = state.and_then(|(state, needs)| {
            self.slots.save_with(slot, &state, size, &rgba, &needs).map_err(|e| e.to_string())
        });
        match &saved {
            Ok(()) => log::info!(target: "state", "state saved to slot {slot}"),
            Err(e) => log::warn!(target: "state", "slot {slot} not saved: {e}"),
        }
        saved
    }

    /// **Saves the state in a file,** whole, with no files beside it.
    ///
    /// # Errors
    /// Why it was not saved.
    pub fn save_file(&mut self, path: &Path) -> Result<(), String> {
        if self.stopped.is_some() {
            return Err("the game has stopped".into());
        }
        let state = self.console.save()?;
        if state.is_empty() {
            return Err("the console gave no state".into());
        }
        let file = forge_state::pack(self.emulator.name, &self.id, &state);
        files::replace(path, &file).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Goes on from a state, and says whether a save that is kept was another. Those are the
    /// state's from now on, as the game works with that memory too, and each one from before
    /// is copied beside itself first. The game is not "stopped" after it, and the console is
    /// told who is plugged in again.
    pub(crate) fn go_on_from(
        &mut self,
        state: &[u8],
        files: Option<&Path>,
    ) -> Result<bool, String> {
        let before: Vec<Option<Vec<u8>>> = (self.kept.iter())
            .map(|kept| kept_now(&*self.console, kept.which).map(<[u8]>::to_vec))
            .collect();
        let cannot_keep = |e: std::io::Error| format!("the save cannot be kept: {e}");
        // A console that has stopped may have no state to go back to, so the saves are copied
        // before. One without saves that are kept needs none.
        let undo = match self.stopped {
            None if !self.kept.is_empty() => {
                self.console.save().ok().filter(|undo| !undo.is_empty())
            }
            _ => None,
        };
        if undo.is_none() {
            for (kept, before) in self.kept.iter().zip(&before) {
                if let Some(before) = before {
                    kept.file.back_up(before).map_err(cannot_keep)?;
                }
            }
        }
        self.console.load_from(state, files)?;
        let mut differs = false;
        for (kept, before) in self.kept.iter().zip(&before) {
            let Some(before) = before else { continue };
            if kept_now(&*self.console, kept.which) == Some(before) {
                continue;
            }
            differs = true;
            if let Some(undo) = &undo
                && let Err(e) = kept.file.back_up(before)
            {
                self.console.load_state(undo)?;
                return Err(cannot_keep(e));
            }
        }
        self.plug(self.plugged, true);
        for kept in &mut self.kept {
            kept.last_gen = None;
        }
        Ok(differs)
    }

    /// **Goes on from a slot's state,** and says whether the game's saves differ from those
    /// from before (they were copied first). The host makes the game go on
    /// ([`Session::stopped`] is still what it was).
    ///
    /// # Errors
    /// Why it was not loaded, in words for the player. Nothing changed then.
    #[cfg(not(target_family = "wasm"))]
    pub fn load_slot(&mut self, slot: usize) -> Result<bool, String> {
        if slot >= SLOTS {
            return Err(format!("there is no slot {slot}"));
        }
        let files = self.slots.files().ok();
        let state = self.slots.load(slot)?;
        let loaded = self.go_on_from(&state, files.as_deref());
        match &loaded {
            Ok(_) => log::info!(target: "state", "state loaded from slot {slot}"),
            Err(why) => log::warn!(target: "state", "slot {slot} not loaded: {why}"),
        }
        loaded
    }

    /// **Goes on from a state in a file**, as [`Session::save_file`] writes it, or by a slot's
    /// number (`--state`).
    ///
    /// # Errors
    /// Why it was not loaded.
    #[cfg(not(target_family = "wasm"))]
    pub fn load_named(&mut self, name: &str) -> Result<bool, String> {
        // A slot's state has its files beside it, and a file's has them in it.
        let files = self.slots.files().ok().filter(|_| name.parse::<usize>().is_ok());
        let state = self.slots.load_named(name)?;
        self.go_on_from(&state, files.as_deref())
    }

    /// **Goes on from a state in a file,** as [`Session::save_file`] writes it.
    ///
    /// # Errors
    /// Why it was not loaded, in words for the player. Nothing changed then.
    #[cfg(not(target_family = "wasm"))]
    pub fn load_file(&mut self, path: &Path) -> Result<bool, String> {
        let state = self.slots.load_path(path)?;
        self.go_on_from(&state, None)
    }

    /// The picture of a slot's state: its size, and four bytes for each dot.
    #[must_use]
    pub fn slot_picture(&self, slot: usize) -> Option<((u32, u32), Vec<u8>)> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.slots.picture(slot)
        }
        #[cfg(target_family = "wasm")]
        {
            self.far_slots.iter().find(|far| far.slot == slot)?.picture.clone()
        }
    }

    /// What is in the slots now, as their host keeps them.
    #[cfg(target_family = "wasm")]
    pub fn show_slots(&mut self, slots: Vec<FarSlot>) {
        self.far_slots = slots;
    }

    /// The ten slots, with when each was saved.
    #[must_use]
    pub fn slots(&self) -> Vec<SlotNow> {
        #[cfg(not(target_family = "wasm"))]
        {
            (0..SLOTS)
                .map(|slot| {
                    let state = self.slots.state_path(slot);
                    let saved = std::fs::metadata(&state).and_then(|m| m.modified()).ok();
                    SlotNow { slot, saved, picture: state.with_extension("bmp"), state }
                })
                .collect()
        }
        #[cfg(target_family = "wasm")]
        {
            let saved = |slot| self.far_slots.iter().find(|far| far.slot == slot);
            (0..forge_menu::SLOTS)
                .map(|slot| SlotNow {
                    slot,
                    saved: saved(slot).map(|far| far.saved),
                    state: PathBuf::new(),
                    picture: PathBuf::new(),
                })
                .collect()
        }
    }

    /// The slots as the menu shows them.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn shown_slots(&self) -> [Option<forge_menu::Slot>; SLOTS] {
        self.slots.shown()
    }

    /// Whether a slot has a state.
    #[must_use]
    pub fn is_used(&self, slot: usize) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            self.slots.is_used(slot)
        }
        #[cfg(target_family = "wasm")]
        {
            self.far_slots.iter().any(|far| far.slot == slot)
        }
    }

    /// Where the session's files are.
    #[must_use]
    pub fn paths(&self) -> Paths {
        let file = |which| {
            let kept = self.kept.iter().find(|kept| kept.which == which)?;
            Some(kept.file.path().to_owned())
        };
        #[cfg(not(target_family = "wasm"))]
        let states = self.slots.folder().to_owned();
        #[cfg(target_family = "wasm")]
        let states = PathBuf::new();
        Paths {
            data: self.data_dir.clone(),
            save: file(Which::Battery),
            cards: (0..PLAYERS).filter_map(|port| file(Which::Card(port))).collect(),
            states,
            screenshots: self.data_dir.join("screenshots"),
            settings: self.files.then(|| self.data_dir.join("settings.txt")),
        }
    }

    /// How the game is played: each control on a gamepad and what it does in this game
    /// ([`super::Console::hints`]).
    #[must_use]
    pub fn hints(&self) -> Vec<(String, String)> {
        self.console.hints()
    }

    /// The console's memory, by name, for tools and scripts.
    #[must_use]
    pub fn memory(&self) -> &'static [super::Memory] {
        self.console.memory()
    }

    /// Reads a region of the console's memory.
    ///
    /// # Errors
    /// There is no such region, or it does not have so much.
    pub fn read_memory(&mut self, region: &str, at: u64, into: &mut [u8]) -> Result<(), String> {
        let index = self.region(region)?;
        self.console.read_memory(index, at, into)
    }

    /// Writes into a region of the console's memory.
    ///
    /// # Errors
    /// There is no such region, it does not have so much, or it cannot be written.
    pub fn write_memory(&mut self, region: &str, at: u64, from: &[u8]) -> Result<(), String> {
        let index = self.region(region)?;
        self.console.write_memory(index, at, from)
    }

    /// Delivers an asynchronous binary feedback payload from a host GPU packet renderer to the
    /// console (e.g., 1x framebuffer readback for CPU-readback effects).
    pub fn gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        self.console.gpu_feedback(format, data);
    }

    fn region(&self, name: &str) -> Result<usize, String> {
        let regions = self.console.memory();
        regions
            .iter()
            .position(|r| r.name == name)
            .ok_or_else(|| format!("the console has no memory called '{name}'"))
    }
}

/// Resamples a picture whose dots are not square (such as 640 by 240 on a 4:3 television) into square dots at `shape`
/// (width / height) so saved slot thumbnails keep their displayed proportions. Already-square pictures are borrowed without copying.
#[cfg(not(target_family = "wasm"))]
fn shape_picture<'a>(
    size: (u32, u32),
    rgba: &'a [u8],
    shape: f64,
) -> ((u32, u32), std::borrow::Cow<'a, [u8]>) {
    use std::borrow::Cow;
    let (w, h) = size;
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if w == 0 || h == 0 || !shape.is_finite() || shape <= 0.0 || rgba.len() != expected {
        return (size, Cow::Borrowed(rgba));
    }
    let current = f64::from(w) / f64::from(h);
    if (current / shape - 1.0).abs() < 0.01 {
        return (size, Cow::Borrowed(rgba));
    }
    // Expand the shorter axis when the result fits in 640x480; otherwise shrink the longer axis so high-scale pictures stay compact.
    const EXPAND_LIMIT: u64 = 640 * 480;
    let (new_w, new_h) = if current > shape {
        let expanded_h = (f64::from(w) / shape).round().clamp(1.0, 2160.0) as u32;
        if u64::from(w) * u64::from(expanded_h) <= EXPAND_LIMIT {
            (w, expanded_h)
        } else {
            ((f64::from(h) * shape).round().clamp(1.0, 3840.0) as u32, h)
        }
    } else {
        let expanded_w = (f64::from(h) * shape).round().clamp(1.0, 3840.0) as u32;
        if u64::from(expanded_w) * u64::from(h) <= EXPAND_LIMIT {
            (expanded_w, h)
        } else {
            (w, (f64::from(w) / shape).round().clamp(1.0, 2160.0) as u32)
        }
    };
    if (new_w, new_h) == (w, h) {
        return (size, Cow::Borrowed(rgba));
    }
    let mut out = vec![0u8; (new_w as usize) * (new_h as usize) * 4];
    let src_row_bytes = (w as usize) * 4;
    if new_w == w {
        for y in 0..new_h as usize {
            let sy = (y as u64 * u64::from(h) / u64::from(new_h)) as usize;
            let dst = y * src_row_bytes;
            let src = sy * src_row_bytes;
            out[dst..dst + src_row_bytes].copy_from_slice(&rgba[src..src + src_row_bytes]);
        }
    } else {
        let dst_row_bytes = (new_w as usize) * 4;
        for y in 0..new_h as usize {
            let sy = (y as u64 * u64::from(h) / u64::from(new_h)) as usize;
            let src_row = &rgba[sy * src_row_bytes..(sy + 1) * src_row_bytes];
            let dst_row = &mut out[y * dst_row_bytes..(y + 1) * dst_row_bytes];
            for x in 0..new_w as usize {
                let sx = (x as u64 * u64::from(w) / u64::from(new_w)) as usize;
                dst_row[x * 4..x * 4 + 4].copy_from_slice(&src_row[sx * 4..sx * 4 + 4]);
            }
        }
    }
    ((new_w, new_h), Cow::Owned(out))
}

/// 64-bit FNV-1a checksum used to detect changes in battery-backed save RAM.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod shape_tests {
    use super::shape_picture;

    #[test]
    fn a_640_by_240_picture_becomes_640_by_480_at_four_by_three() {
        let mut rgba = vec![0u8; 640 * 240 * 4];
        for y in 0..240usize {
            for x in 0..640usize {
                rgba[(y * 640 + x) * 4] = y as u8;
            }
        }
        let ((w, h), out) = shape_picture((640, 240), &rgba, 4.0 / 3.0);
        assert_eq!((w, h), (640, 480));
        assert_eq!(out.len(), 640 * 480 * 4);
        assert_eq!(out[0], 0);
        assert_eq!(out[640 * 4], 0);
        assert_eq!(out[2 * 640 * 4], 1);
        assert_eq!(out[479 * 640 * 4], 239);
    }

    #[test]
    fn an_already_square_picture_is_kept_as_it_is() {
        let rgba = vec![7u8; 240 * 160 * 4];
        let (size, out) = shape_picture((240, 160), &rgba, 1.5);
        assert_eq!(size, (240, 160));
        assert!(matches!(out, std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn a_high_scale_non_square_picture_shrinks_the_long_axis_instead_of_growing_huge() {
        let rgba = vec![5u8; 2560 * 960 * 4];
        let ((w, h), out) = shape_picture((2560, 960), &rgba, 4.0 / 3.0);
        assert_eq!((w, h), (1280, 960));
        assert_eq!(out.len(), 1280 * 960 * 4);
    }
}
