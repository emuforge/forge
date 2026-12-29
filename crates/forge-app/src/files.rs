//! Games, and what is kept for them. A game's file is only ever read.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use sha1::{Digest, Sha1};

static BRIDGE_DIR: OnceLock<PathBuf> = OnceLock::new();
static BRIDGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Sets the private runtime directory used by [`BridgedPath`] when bridging virtual paths
/// (such as Android SAF `/picked/...` handles) across dynamic core library boundaries.
pub fn set_bridge_dir(dir: PathBuf) {
    let _ = fs::remove_dir_all(&dir);
    let _ = BRIDGE_DIR.set(dir);
}

/// Bridges a virtual game path (such as Android SAF `/picked/...`) into a real OS path that a
/// dynamically loaded core library can open directly, preserving the filename and extension.
///
/// For real filesystem paths, this is a zero-cost wrapper. Any ephemeral runtime handle or
/// symlink is cleaned up automatically when dropped.
pub struct BridgedPath {
    path: PathBuf,
    cleanup_dir: Option<PathBuf>,
    _backing: Option<File>,
}

impl BridgedPath {
    /// Ensures `path` is openable by an external dynamic library via standard OS file calls.
    ///
    /// # Errors
    /// The virtual path could not be opened or bridged.
    pub fn open(path: &Path, fallback_dir: Option<&Path>) -> Result<Self, String> {
        if forge_disc::opened::has_source(path) || path.exists() {
            return Ok(Self { path: path.to_path_buf(), cleanup_dir: None, _backing: None });
        }
        let wrong = |e: &dyn std::fmt::Display| format!("cannot read {}: {e}", path.display());
        let mut src = forge_disc::opened::open(path).map_err(|e| wrong(&e))?;
        let base = BRIDGE_DIR
            .get()
            .cloned()
            .or_else(|| fallback_dir.map(|d| d.join(".bridge")))
            .unwrap_or_else(|| std::env::temp_dir().join("emuforge-bridge"));
        let seq = BRIDGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let run_dir = base.join(format!("{}-{seq}", std::process::id()));
        fs::create_dir_all(&run_dir).map_err(|e| wrong(&e))?;

        let raw_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("game.bin");
        let safe_name: String = raw_name
            .chars()
            .map(|c| if c == '/' || c == '\\' || c == '\0' { '_' } else { c })
            .collect();
        let dest = run_dir.join(if safe_name.is_empty() { "game.bin" } else { &safe_name });

        // Prefer zero-copy `/proc/self/fd/<fd>` symlink when the OS allows reopening the handle.
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let proc_fd = PathBuf::from(format!("/proc/self/fd/{}", src.as_raw_fd()));
            if std::os::unix::fs::symlink(&proc_fd, &dest).is_ok() {
                if File::open(&dest).is_ok() {
                    return Ok(Self {
                        path: dest,
                        cleanup_dir: Some(run_dir),
                        _backing: Some(src),
                    });
                }
                let _ = fs::remove_file(&dest);
            }
        }

        // Fall back to an ephemeral app-private copy deleted immediately on Drop (never modifies
        // the player's ROM storage).
        let copy = {
            let mut out = File::create(&dest).map_err(|e| {
                let _ = fs::remove_dir_all(&run_dir);
                wrong(&e)
            })?;
            io::copy(&mut src, &mut out)
        };
        if let Err(e) = copy {
            let _ = fs::remove_dir_all(&run_dir);
            return Err(wrong(&e));
        }
        Ok(Self { path: dest, cleanup_dir: Some(run_dir), _backing: None })
    }

    /// The path itself, for a core that reads its game through the host
    /// ([`forge_disc::opened::open_at`]).
    #[must_use]
    pub fn as_is(path: &Path) -> Self {
        Self { path: path.to_path_buf(), cleanup_dir: None, _backing: None }
    }

    /// Whether [`Self::open`] may copy a game that is too large for that: a disc's image that the
    /// player picked, whose path only this app can open.
    #[must_use]
    pub fn is_costly(path: &Path) -> bool {
        !path.exists()
            && !forge_disc::opened::has_source(path)
            && forge_disc::opened::open(path)
                .and_then(|file| file.metadata())
                .is_ok_and(|file| file.len() > LARGEST)
    }

    /// The OS-openable path to pass into a dynamic core.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for BridgedPath {
    fn drop(&mut self) {
        if let Some(dir) = self.cleanup_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// More than any cartridge has: the largest Nintendo DS cartridges are 512 MiB. It only keeps a
/// file that is not a game from filling memory.
pub(crate) const LARGEST: u64 = 512 << 20;

/// More than any compressed CD CHD image read into memory (such as on WebAssembly).
pub(crate) const LARGEST_DISC: u64 = 1 << 30;

fn wants_raw_zip(kinds: &[&str]) -> bool {
    kinds.iter().any(|kind| kind.eq_ignore_ascii_case("zip"))
}

fn archive_has_disc(archive: &forge_zip::Archive<'_>) -> bool {
    archive.entries().iter().filter(|e| !e.is_dir()).any(|e| {
        e.name().rsplit_once('.').is_some_and(|(_, ext)| {
            ext.eq_ignore_ascii_case("cue") || ext.eq_ignore_ascii_case("chd")
        })
    })
}

fn unpack_zip(data: &[u8], kinds: &[&str], reject_disc: bool) -> Result<(Vec<u8>, String), String> {
    let archive = forge_zip::Archive::open(data)?;
    // On in-memory hosts (such as WebAssembly), reject zipped disc images before matching
    // cartridge extensions (some consoles such as Mega Drive include `.bin` for cartridges, which
    // would otherwise match a `.cue` + `.bin` CD track).
    if reject_disc && archive_has_disc(&archive) {
        return Err(
            "zipped disc images are not supported in memory; pass the .chd file directly".into()
        );
    }
    let kind_of = |name: &str| {
        let end = name.rsplit_once('.').map_or("", |(_, end)| end);
        kinds.iter().position(|kind| kind.eq_ignore_ascii_case(end))
    };
    let best = archive
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.is_dir())
        .filter_map(|(idx, entry)| Some((kind_of(entry.name())?, idx, entry.name())))
        .min_by_key(|(rank, _, _)| *rank);
    if let Some((_, idx, name)) = best {
        let bytes = archive.read_entry(idx, LARGEST)?;
        return Ok((bytes, name.to_owned()));
    }
    Err(format!("there is no .{} file in it", kinds.join(" or .")))
}

/// Reads a game from a file, or from a `.zip`: the first file whose name ends with a dot and one of
/// these kinds. When there are several, the kind that comes first here is what counts first. (A
/// game can come with another chip, whose file can be before its own.)
pub fn read_game(path: &Path, kinds: &[&str]) -> Result<Vec<u8>, String> {
    read_game_named(path, kinds).map(|(bytes, _)| bytes)
}

/// In-memory named companion files unpacked from a `.zip` archive.
pub type CompanionList = Vec<(String, Arc<[u8]>)>;

/// Reads sibling companion files from a `.zip` archive (excluding `skip_entry`, directories,
/// and any file larger than `LARGEST`). Returns an empty list if `data` is not a valid `.zip`
/// or has no companion entries.
#[must_use]
pub fn read_zip_companions(data: &[u8], skip_entry: &str) -> CompanionList {
    if !forge_zip::is_zip(data) {
        return Vec::new();
    }
    let Ok(archive) = forge_zip::Archive::open(data) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut total: u64 = 0;
    for (idx, entry) in archive.entries().iter().enumerate() {
        if entry.is_dir() || entry.name() == skip_entry {
            continue;
        }
        if total >= LARGEST {
            break;
        }
        if let Ok(bytes) = archive.read_entry(idx, LARGEST.saturating_sub(total)) {
            total = total.saturating_add(bytes.len() as u64);
            out.push((entry.name().to_owned(), Arc::from(bytes)));
        }
    }
    out
}

/// Like [`read_game`], also returning the game's filename (or the inner entry's name when unpacked
/// from a `.zip`) and any sibling companion entries unpacked from the `.zip`.
pub(crate) fn read_game_named_with_companions(
    path: &Path,
    kinds: &[&str],
) -> Result<(Vec<u8>, String, CompanionList), String> {
    let wrong = |e: &dyn std::fmt::Display| format!("cannot read {}: {e}", path.display());
    // A file that the player picked on Android is opened as the picker allows.
    let mut file = forge_disc::opened::open(path).map_err(|e| wrong(&e))?;
    let bytes = read(&mut file).map_err(|e| wrong(&e))?;
    let fallback = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) || wants_raw_zip(kinds) {
        return Ok((bytes, fallback, Vec::new()));
    }
    let (rom, name) = unpack_zip(&bytes, kinds, false).map_err(|e| wrong(&e))?;
    let companions = read_zip_companions(&bytes, &name);
    Ok((rom, name, companions))
}

/// Like [`read_game`], also returning the game's filename (or the inner entry's name when unpacked
/// from a `.zip`). Does not decompress sibling companion entries from `.zip` archives.
pub(crate) fn read_game_named(path: &Path, kinds: &[&str]) -> Result<(Vec<u8>, String), String> {
    let wrong = |e: &dyn std::fmt::Display| format!("cannot read {}: {e}", path.display());
    let mut file = forge_disc::opened::open(path).map_err(|e| wrong(&e))?;
    let bytes = read(&mut file).map_err(|e| wrong(&e))?;
    let fallback = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) || wants_raw_zip(kinds) {
        return Ok((bytes, fallback));
    }
    unpack_zip(&bytes, kinds, false).map_err(|e| wrong(&e))
}

/// Reads a game from bytes in memory. When `data` is a `.zip` archive and `"zip"` is not itself in
/// `kinds`, the best matching entry is unpacked using `forge-zip` (with zero Wasm host imports).
/// Returns `(bytes, name)`, where `name` is the inner entry's name if unpacked or `fallback_name`.
///
/// # Errors
/// `data` is too large, or is a `.zip` that cannot be unpacked.
pub fn read_game_bytes_named(
    data: &[u8],
    kinds: &[&str],
    fallback_name: &str,
) -> Result<(Vec<u8>, String), String> {
    if data.len() as u64 > LARGEST {
        return Err("it is too large for a game".into());
    }
    if forge_zip::is_zip(data) {
        if wants_raw_zip(kinds) {
            if let Ok(archive) = forge_zip::Archive::open(data)
                && archive_has_disc(&archive)
            {
                return Err(
                    "cannot read zip: zipped disc images are not supported in memory; pass the .chd file directly"
                        .into(),
                );
            }
            return Ok((data.to_vec(), fallback_name.to_owned()));
        }
        return unpack_zip(data, kinds, true).map_err(|e| format!("cannot read zip: {e}"));
    }
    Ok((data.to_vec(), fallback_name.to_owned()))
}

/// Reads a game from bytes in memory without copying when `data` is not a `.zip` archive (or
/// `"zip"` is listed in `kinds`). Useful for large cartridges (such as 256-512 MiB DS ROMs) on
/// memory-constrained hosts like WebAssembly.
///
/// # Errors
/// `data` is too large, or is a `.zip` that cannot be unpacked.
pub fn read_game_cow<'a>(data: &'a [u8], kinds: &[&str]) -> Result<Cow<'a, [u8]>, String> {
    if data.len() as u64 > LARGEST {
        return Err("it is too large for a game".into());
    }
    if forge_zip::is_zip(data) {
        if wants_raw_zip(kinds) {
            if let Ok(archive) = forge_zip::Archive::open(data)
                && archive_has_disc(&archive)
            {
                return Err(
                    "cannot read zip: zipped disc images are not supported in memory; pass the .chd file directly"
                        .into(),
                );
            }
            return Ok(Cow::Borrowed(data));
        }
        return unpack_zip(data, kinds, true)
            .map(|(bytes, _)| Cow::Owned(bytes))
            .map_err(|e| format!("cannot read zip: {e}"));
    }
    Ok(Cow::Borrowed(data))
}

/// Reads a game from bytes in memory. A `.zip` archive is unpacked automatically unless `"zip"` is
/// itself listed in `kinds`.
///
/// # Errors
/// `data` is too large, or is a `.zip` that cannot be unpacked.
pub fn read_game_bytes(data: &[u8], kinds: &[&str]) -> Result<Vec<u8>, String> {
    read_game_bytes_named(data, kinds, "").map(|(bytes, _)| bytes)
}

fn read(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    from.take(LARGEST + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LARGEST {
        return Err(io::Error::other("it is too large for a game"));
    }
    Ok(data)
}

/// What identifies a game without an id of its own: the SHA-1 of its data. A header that is not
/// the game's has to be left out first.
pub fn game_id(data: &[u8]) -> String {
    Sha1::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Where the emulator with this name keeps its files, unless it is told another place.
pub fn default_data_dir(emulator: &str) -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(target_os = "windows") {
        var("APPDATA").map(|p| p.join(emulator))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|p| p.join("Library/Application Support").join(emulator))
    } else if cfg!(target_os = "ios") {
        // Each iOS app lives in its own sandbox; `Documents` is exposed directly in Files.app
        // when `UIFileSharingEnabled` and `LSSupportsOpeningDocumentsInPlace` are set.
        var("HOME").map(|p| p.join("Documents"))
    } else {
        var("XDG_DATA_HOME")
            .or_else(|| var("HOME").map(|p| p.join(".local/share")))
            .map(|p| p.join(emulator))
    }
}

/// Writes a file so that it is either whole and new, or still the old one.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("new");
    let mut file = File::create(&new)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(&new, path)
}

/// The memory that a game's battery keeps, as a file, or the player's own save for a port.
pub struct Battery {
    path: PathBuf,
    written: Vec<u8>,
    needs_retry: bool,
    #[cfg(not(target_family = "wasm"))]
    pending: Option<std::thread::JoinHandle<(bool, Vec<u8>)>>,
    #[cfg(not(target_family = "wasm"))]
    spare: Vec<u8>,
}

impl Battery {
    fn from_written(path: PathBuf, written: Vec<u8>) -> Self {
        Self {
            path,
            written,
            needs_retry: false,
            #[cfg(not(target_family = "wasm"))]
            pending: None,
            #[cfg(not(target_family = "wasm"))]
            spare: Vec::new(),
        }
    }

    /// Opens a game's save. `now` is what the cartridge has, and `load` puts a save into it. A
    /// save that cannot be used is an error, so that it is never written over.
    pub fn open(
        path: PathBuf,
        now: &[u8],
        load: impl FnOnce(&[u8]) -> bool,
    ) -> Result<Self, String> {
        match fs::read(&path) {
            Ok(kept) if load(&kept) => Ok(Self::from_written(path, kept)),
            Ok(_) => Err(format!(
                "the save {} does not fit this game. Move it away to start without it",
                path.display()
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok(Self::from_written(path, now.to_vec()))
            }
            Err(e) => Err(format!("cannot read the save {}: {e}", path.display())),
        }
    }

    /// A save that was read already: `written` is what the file has, or what the console has
    /// when there is no file yet. Only what differs from it is written.
    pub fn read_before(path: PathBuf, written: Vec<u8>) -> Self {
        Self::from_written(path, written)
    }

    /// Keeps a copy of this save beside it, before a state with another one is loaded. The last
    /// ten that differ are kept.
    ///
    /// # Errors
    /// It cannot be written. Then the state must not be loaded.
    pub fn back_up(&self, now: &[u8]) -> io::Result<()> {
        let path = |n| self.path.with_extension(format!("before-state-{n}.sav"));
        let mut oldest = None;
        for n in 0..BACKUPS {
            let path = path(n);
            match fs::read(&path) {
                Ok(kept) if kept == now => return Ok(()),
                Ok(_) => {
                    let at = fs::metadata(&path)?.modified()?;
                    if oldest.as_ref().is_none_or(|(before, _)| at < *before) {
                        oldest = Some((at, path));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => return replace(&path, now),
                Err(e) => return Err(e),
            }
        }
        oldest.map_or(Ok(()), |(_, path)| replace(&path, now))
    }

    /// Where the save is kept.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether a previous synchronous or background write failed and must be retried even if the
    /// console's save generation counter has not advanced.
    #[must_use]
    pub fn needs_retry(&self) -> bool {
        self.needs_retry
    }

    /// Reaps a finished background write without blocking so [`Self::needs_retry`] reflects its
    /// outcome immediately.
    pub fn poll(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        if self.pending.as_ref().is_some_and(std::thread::JoinHandle::is_finished) {
            self.flush();
        }
    }

    /// Waits for any in-flight background write to finish and recycles its buffer.
    pub fn flush(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(handle) = self.pending.take() {
            match handle.join() {
                Ok((ok, buf)) => {
                    self.spare = buf;
                    if !ok {
                        // Force a retry on the next `keep()` if the async write failed.
                        self.written.clear();
                        self.needs_retry = true;
                    }
                }
                Err(_) => {
                    self.written.clear();
                    self.needs_retry = true;
                }
            }
        }
    }

    fn update_written(&mut self, now: &[u8]) {
        if self.written.len() == now.len() {
            self.written.copy_from_slice(now);
        } else {
            self.written.clear();
            self.written.extend_from_slice(now);
        }
    }

    /// Writes the save synchronously if it has changed.
    pub fn keep(&mut self, now: &[u8]) {
        self.flush();
        if !self.needs_retry && self.written == now {
            return;
        }
        match replace(&self.path, now) {
            Ok(()) => {
                self.update_written(now);
                self.needs_retry = false;
            }
            Err(e) => {
                self.needs_retry = true;
                log::error!(target: "app", "cannot write the save {}: {e}", self.path.display())
            }
        }
    }

    /// Writes the save on a background thread if it has changed, without blocking the caller.
    ///
    /// Returns `true` if `now` is already persisted or was handed to the background writer, or
    /// `false` if a previous background write is still in flight (so callers can retry later).
    pub fn keep_async(&mut self, now: &[u8]) -> bool {
        #[cfg(target_family = "wasm")]
        {
            self.keep(now);
            !self.needs_retry
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(handle) = self.pending.as_ref() {
                if !handle.is_finished() {
                    return false;
                }
                self.flush();
            }
            if !self.needs_retry && self.written == now {
                return true;
            }
            self.update_written(now);
            self.needs_retry = false;
            let mut buf = std::mem::take(&mut self.spare);
            if buf.len() == now.len() {
                buf.copy_from_slice(now);
            } else {
                buf.clear();
                buf.extend_from_slice(now);
            }
            let path = self.path.clone();
            match std::thread::Builder::new().name("forge-save".into()).spawn(move || {
                let ok = match replace(&path, &buf) {
                    Ok(()) => true,
                    Err(e) => {
                        log::error!(
                            target: "app",
                            "cannot write the save {}: {e}",
                            path.display()
                        );
                        false
                    }
                };
                (ok, buf)
            }) {
                Ok(handle) => {
                    self.pending = Some(handle);
                    true
                }
                Err(e) => {
                    log::warn!(target: "app", "cannot spawn save thread: {e}");
                    if let Err(err) = replace(&self.path, now) {
                        log::error!(
                            target: "app",
                            "cannot write the save {}: {err}",
                            self.path.display()
                        );
                        self.written.clear();
                        self.needs_retry = true;
                    }
                    !self.needs_retry
                }
            }
        }
    }
}

impl Drop for Battery {
    fn drop(&mut self) {
        self.flush();
    }
}

/// How many saves from before a state was loaded are kept.
const BACKUPS: usize = 10;

/// Writes a JPEG file, with a number in its name that is not taken. The picture has three bytes
/// for each dot.
#[cfg(not(target_family = "wasm"))]
pub fn screenshot(
    folder: &Path,
    name: &str,
    size: (u32, u32),
    rgb: &[u8],
) -> Result<PathBuf, String> {
    let sizes = (u16::try_from(size.0), u16::try_from(size.1));
    let (Ok(width), Ok(height)) = sizes else { return Err("the picture is too large".into()) };
    let mut data = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut data, 95);
    // Every dot keeps its own colour.
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    let encoded = encoder.encode(rgb, width, height, jpeg_encoder::ColorType::Rgb);
    encoded.map_err(|e| e.to_string())?;
    fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    for n in 1.. {
        let path = folder.join(format!("{name}-{n}.jpg"));
        match File::create_new(&path) {
            Ok(mut file) => {
                return file.write_all(&data).map(|()| path).map_err(|e| e.to_string());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    unreachable!()
}

/// Writes a picture as a PNG file, with four bytes for each dot, and makes its folder.
///
/// # Errors
/// It cannot be written, in words for whoever asked.
#[cfg(not(target_family = "wasm"))]
pub fn write_png(path: &Path, size: (u32, u32), rgba: &[u8]) -> Result<(), String> {
    let data = png_of(size, rgba)?;
    if let Some(folder) = path.parent().filter(|f| !f.as_os_str().is_empty()) {
        fs::create_dir_all(folder).map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    }
    replace(path, &data).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// A picture as a PNG file's bytes. It has four bytes for each dot.
///
/// # Errors
/// It has not as many bytes as its size says.
#[cfg(not(target_family = "wasm"))]
pub fn png_of((width, height): (u32, u32), rgba: &[u8]) -> Result<Vec<u8>, String> {
    if rgba.len() != width as usize * height as usize * 4 {
        return Err(format!("a picture of {width} by {height} has {} bytes", rgba.len()));
    }
    let mut data = Vec::new();
    let mut encoder = png::Encoder::new(&mut data, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(data)
}

/// A picture as a BMP file of 32 bits. It has four bytes for each dot.
pub fn write_bmp((width, height): (u32, u32), rgba: &[u8]) -> Vec<u8> {
    let mut data = b"BM".to_vec();
    let mut words = |values: &[u32]| {
        values.iter().for_each(|v| data.extend_from_slice(&v.to_le_bytes()));
    };
    // The height is negative, as the first line is the top one. Then 1 plane of 32 bits.
    let down = height.wrapping_neg();
    words(&[54 + width * height * 4, 0, 54, 40, width, down, 1 | 32 << 16, 0, 0, 0, 0, 0, 0]);
    data.extend(rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0xff]));
    data
}

/// Reads what [`write_bmp`] has written, if it is that.
pub fn read_bmp(data: &[u8]) -> Option<((u32, u32), Vec<u8>)> {
    let (head, rest) = data.split_at_checked(54)?;
    let word = |at: usize| Some(u32::from_le_bytes(head.get(at..at + 4)?.try_into().ok()?));
    let (width, height) = (word(18)?, word(22)?.wrapping_neg());
    let whole = head.starts_with(b"BM") && word(10)? == 54 && word(26)? == 1 | 32 << 16;
    let length = width.checked_mul(height)?.checked_mul(4)? as usize;
    if !whole || length == 0 || rest.len() != length {
        return None;
    }
    let rgba = rest.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0xff]);
    Some(((width, height), rgba.collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("forge-app-{}-{name}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_cartridge_of_64_mib_is_read_and_one_larger_than_the_limit_is_not() {
        let mut big = io::repeat(0).take(64 << 20);
        assert_eq!(read(&mut big).unwrap().len(), 64 << 20);
        let mut too_big = io::repeat(0).take(LARGEST + 1);
        assert!(read(&mut too_big).is_err());
    }

    #[test]
    fn a_game_is_read_from_a_zip_and_by_itself() {
        let folder = folder("zip");
        let (plain, zipped) = (folder.join("a.nes"), folder.join("a.ZIP"));
        fs::write(&plain, b"a game").unwrap();
        let mut zip = zip::ZipWriter::new(File::create(&zipped).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in [("read me.txt", &b"no"[..]), ("A.NES", b"a game")] {
            zip.start_file(name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        assert_eq!(read_game(&plain, &["nes"]).unwrap(), b"a game");
        assert_eq!(read_game(&zipped, &["fds", "nes"]).unwrap(), b"a game");
        assert!(read_game(&folder.join("none.nes"), &["nes"]).is_err());

        // With two, the kind that comes first is the game, and then the first of its files
        let two = folder.join("two.zip");
        let mut zip = zip::ZipWriter::new(File::create(&two).unwrap());
        let files = [("chip.bin", "a chip"), ("game.MD", "a game"), ("more.md", "another")];
        for (name, data) in files {
            zip.start_file(name, options).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        assert_eq!(read_game(&two, &["md", "bin"]).unwrap(), b"a game");
        assert_eq!(read_game(&two, &["bin", "md"]).unwrap(), b"a chip");
        assert!(read_game(&two, &["nes"]).is_err());
    }

    #[test]
    fn a_save_is_the_same_when_it_is_opened_again() {
        let path = folder("same").join("saves/a.sav");
        let mut battery =
            Battery::open(path.clone(), &[0; 4], |_| panic!("there is none")).unwrap();
        battery.keep(&[0; 4]);
        assert!(!path.exists(), "nothing has changed");
        battery.keep(&[1, 2, 3, 4]);
        let mut loaded = Vec::new();
        Battery::open(path, &[0; 4], |kept| {
            loaded = kept.to_vec();
            true
        })
        .unwrap();
        assert_eq!(loaded, [1, 2, 3, 4]);
    }

    #[test]
    fn a_save_that_does_not_fit_is_an_error_and_is_left_alone() {
        let path = folder("fit").join("a.sav");
        fs::write(&path, [9; 3]).unwrap();
        assert!(Battery::open(path.clone(), &[0; 4], |kept| kept.len() == 4).is_err());
        assert_eq!(fs::read(path).unwrap(), [9; 3]);
    }

    #[test]
    fn a_game_s_id_is_the_sha_1_of_its_data() {
        assert_eq!(game_id(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_screenshot_is_a_jpeg_and_never_replaces_another() {
        let folder = folder("shot");
        let rgb = [200; 8 * 8 * 3];
        let [first, second] =
            [(); 2].map(|()| screenshot(&folder, "emu-12", (8, 8), &rgb).unwrap());
        assert_ne!(first, second);
        assert!(fs::read(first).unwrap().starts_with(&[0xff, 0xd8, 0xff]));
        assert!(screenshot(&folder, "emu", (70_000, 1), &[]).is_err());
        assert!(screenshot(&folder, "emu", (8, 8), &rgb[1..]).is_err());
    }

    #[test]
    fn a_picture_is_the_same_after_it_is_written_and_read() {
        let rgba: Vec<u8> = (0..6).flat_map(|i| [i, i * 2, i * 3, 0xff]).collect();
        let data = write_bmp((3, 2), &rgba);
        assert_eq!(read_bmp(&data), Some(((3, 2), rgba)));
        for length in 0..data.len() {
            assert_eq!(read_bmp(&data[..length]), None);
        }
        for at in [0, 10, 18, 22, 25, 26] {
            let mut damaged = data.clone();
            damaged[at] ^= 0x81;
            assert_eq!(read_bmp(&damaged), None, "{at}");
        }
    }

    #[test]
    fn the_last_ten_different_saves_from_before_a_state_are_kept() {
        let folder = folder("backups");
        let path = folder.join("a.sav");
        let battery = Battery::open(path, &[0], |_| true).unwrap();
        let kept = || {
            let files =
                fs::read_dir(&folder).unwrap().map(|f| fs::read(f.unwrap().path()).unwrap());
            let mut kept: Vec<u8> = files.map(|data| data[0]).collect();
            kept.sort_unstable();
            kept
        };
        for save in [1, 1, 2, 1] {
            battery.back_up(&[save]).unwrap();
        }
        assert_eq!(kept(), [1, 2]);
        for save in 3..=12 {
            battery.back_up(&[save]).unwrap();
            // Files that are written at once can have the same time.
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert_eq!(kept().len(), BACKUPS);
        assert!((5..=12).all(|save| kept().contains(&save)), "{:?}", kept());
    }

    #[test]
    fn async_keep_persists_save_off_thread_and_flushes_on_drop() {
        let path = folder("async-keep").join("saves/card.sav");
        {
            let mut battery = Battery::read_before(path.clone(), vec![0u8; 4096]);
            assert!(battery.keep_async(&[0u8; 4096]));
            assert!(!path.exists(), "unchanged buffer must not write");
            let updated = vec![0x5Au8; 4096];
            assert!(battery.keep_async(&updated));
            battery.flush();
            assert_eq!(fs::read(&path).unwrap(), updated);

            // Second update relies on Drop::flush to guarantee durability.
            let final_data = vec![0xA5u8; 4096];
            assert!(battery.keep_async(&final_data));
        }
        assert_eq!(fs::read(&path).unwrap(), vec![0xA5u8; 4096]);
    }
}
