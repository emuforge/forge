//! **A core as a library:** a game that its caller steps a frame at a time, with no window, sound
//! device or gamepad, and no menu or file of settings. It is the C API's (`forge-c`), and a Rust
//! program's that steps a core itself: a front end with its own pace, a tool, a test. It is for a
//! stepped core: one that runs by itself is refused.
//!
//! What the caller cannot do with the frame calls ([`Library::step`], [`Library::picture`],
//! [`Library::sound`], [`Library::save`], [`Library::load`]), it does with the control messages
//! ([`Library::call`]), whose events it reads with [`Library::next_event`].

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::control::{self, Code, Control, Error, Event, Target};
use crate::screen::{Screen, ScreenHost, Shown};
use crate::session::{NotOn, ResetHow, Session, describe};
use crate::standalone::settings;
use crate::standalone::{CompanionFiles, Core, Input, PLAYERS, Pace, Waker};

/// The most events that are kept for a caller that does not read them.
const MOST_EVENTS: usize = 256;

/// A game that its caller steps.
pub struct Library {
    session: Session,
    /// The last picture: four bytes for each dot.
    memory: Vec<u8>,
    scratch: Vec<u8>,
    size: (u32, u32),
    /// Binary GPU command-packet formats accepted by the host (4-byte FourCC tags).
    gpu_formats: Vec<[u8; 4]>,
    /// Optional host viewport dimensions `(width, height)` in physical pixels.
    viewport: Option<(u32, u32)>,
    /// Format tag of the latest GPU packet, or `None` when the latest frame produced CPU pixels.
    gpu_packet_format: Option<[u8; 4]>,
    /// Reusable buffer holding the latest binary GPU command packet.
    gpu_packet: Vec<u8>,
    events: VecDeque<Event>,
    paused: bool,
    frames: u64,
    ended: bool,
}

/// Internal [`ScreenHost`] connecting [`Library`] to [`Screen`] for zero-copy CPU pixels,
/// viewport reporting, and host-rendered binary GPU command packets.
struct LibraryHost<'a> {
    memory: &'a mut Vec<u8>,
    viewport: Option<(u32, u32)>,
    gpu_formats: &'a [[u8; 4]],
    gpu_packet: &'a mut Vec<u8>,
}

impl ScreenHost for LibraryHost<'_> {
    fn map_pixels(&mut self, width: u32, height: u32) -> &mut [u8] {
        self.memory.resize(width as usize * height as usize * 4, 0);
        &mut self.memory[..]
    }

    fn viewport(&self) -> Option<(u32, u32)> {
        self.viewport
    }

    fn accepts_gpu_packet(&self, format: [u8; 4]) -> bool {
        self.gpu_formats.contains(&format)
    }

    fn gpu_packet_buf(&mut self, format: [u8; 4], _size: (u32, u32)) -> Option<&mut Vec<u8>> {
        self.gpu_formats.contains(&format).then_some(self.gpu_packet)
    }
}

/// The values of settings by their ids and as a player sees them (`{"region": "Europe"}`), as
/// places in the core's list.
///
/// # Errors
/// There is no such setting, or it cannot have that value.
pub fn settings_by_name(
    core: Core,
    given: &Map<String, Value>,
) -> Result<Vec<(usize, i32)>, Error> {
    let all = describe(core.emulator, &settings::defaults(core.emulator), true);
    given
        .iter()
        .map(|(id, value)| {
            let setting = all.iter().find(|s| s.id == id).ok_or_else(|| {
                Error::new(Code::BadRequest, format!("there is no setting \"{id}\""))
            })?;
            let value = control::value_of(setting.values, value).ok_or_else(|| {
                Error::new(Code::BadRequest, format!("\"{id}\" cannot be {value}"))
            })?;
            Ok((setting.index, value))
        })
        .collect()
}

impl Library {
    /// **Opens a game,** with its saves and states in `data_dir`, and these settings
    /// ([`settings_by_name`]) before it is turned on. The first picture is there at once.
    ///
    /// # Errors
    /// The game cannot be opened, or the core runs by itself (`not_supported`).
    pub fn open(
        core: Core,
        game: &Path,
        data_dir: &Path,
        settings: &Map<String, Value>,
    ) -> Result<Self, Error> {
        let given = settings_by_name(core, settings)?;
        let failed = |why: String| Error::new(Code::Failed, why);
        let session =
            Session::open(core, game, data_dir, false, &given, Waker::none()).map_err(failed)?;
        if session.pace() == Pace::Own {
            return Err(Error::new(
                Code::NotSupported,
                "this core runs by itself, and a library is only for one that is stepped",
            ));
        }
        let mut library = Self {
            session,
            memory: Vec::new(),
            scratch: Vec::new(),
            size: (0, 0),
            gpu_formats: Vec::new(),
            viewport: None,
            gpu_packet_format: None,
            gpu_packet: Vec::new(),
            events: VecDeque::new(),
            paused: false,
            frames: 0,
            ended: false,
        };
        library.present().map_err(failed)?;
        let (title, id) = (library.session.title().to_owned(), library.session.id().to_owned());
        library.event(Event::GameStarted { title, id });
        Ok(library)
    }

    /// **Opens a game from bytes in memory,** without reading or writing any files on disk (for
    /// WebAssembly and other sandboxed hosts). The first picture is there at once.
    ///
    /// # Errors
    /// The game cannot be opened, or the core runs by itself (`not_supported`).
    pub fn open_bytes(
        core: Core,
        game: &[u8],
        name: &str,
        settings: &Map<String, Value>,
    ) -> Result<Self, Error> {
        Self::open_bytes_with_companions(core, game, name, settings, CompanionFiles::empty())
    }

    /// Like [`Library::open_bytes`], also supplying host-mounted [`CompanionFiles`] (for
    /// WebAssembly MSU-1, MD+, HDNes packs, palettes, and overlays).
    ///
    /// # Errors
    /// The game cannot be opened, or the core runs by itself (`not_supported`).
    pub fn open_bytes_with_companions(
        core: Core,
        game: &[u8],
        name: &str,
        settings: &Map<String, Value>,
        companions: CompanionFiles,
    ) -> Result<Self, Error> {
        let given = settings_by_name(core, settings)?;
        let failed = |why: String| Error::new(Code::Failed, why);
        let session = Session::open_bytes_with_companions(core, game, name, &given, companions)
            .map_err(failed)?;
        Self::with_session(session)
    }

    /// The same, from files that the host reads ([`Session::open_files`]).
    ///
    /// # Errors
    /// As [`Library::open_bytes`].
    pub fn open_files(
        core: Core,
        path: &std::path::Path,
        settings: &Map<String, Value>,
        companions: CompanionFiles,
    ) -> Result<Self, Error> {
        let given = settings_by_name(core, settings)?;
        let failed = |why: String| Error::new(Code::Failed, why);
        Self::with_session(Session::open_files(core, path, &given, companions).map_err(failed)?)
    }

    fn with_session(session: Session) -> Result<Self, Error> {
        let failed = |why: String| Error::new(Code::Failed, why);
        if session.pace() == Pace::Own {
            return Err(Error::new(
                Code::NotSupported,
                "this core runs by itself, and a library is only for one that is stepped",
            ));
        }
        let mut library = Self {
            session,
            memory: Vec::new(),
            scratch: Vec::new(),
            size: (0, 0),
            gpu_formats: Vec::new(),
            viewport: None,
            gpu_packet_format: None,
            gpu_packet: Vec::new(),
            events: VecDeque::new(),
            paused: false,
            frames: 0,
            ended: false,
        };
        library.present().map_err(failed)?;
        let (title, id) = (library.session.title().to_owned(), library.session.id().to_owned());
        library.event(Event::GameStarted { title, id });
        Ok(library)
    }

    /// The game.
    #[must_use]
    pub fn session(&self) -> &Session {
        &self.session
    }

    fn event(&mut self, event: Event) {
        if self.events.len() == MOST_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// Takes the console's picture.
    fn present(&mut self) -> Result<(), String> {
        let mut unused = Vec::new();
        let mut host = LibraryHost {
            memory: &mut self.memory,
            viewport: self.viewport,
            gpu_formats: &self.gpu_formats,
            gpu_packet: &mut self.gpu_packet,
        };
        let mut screen = Screen::with_host(&mut host, &mut unused, &mut self.scratch);
        let presented = self.session.console().present(&mut screen);
        let shown = screen.finish();
        presented?;
        if let Some(shown) = shown {
            self.size = shown.size();
            match shown {
                Shown::GpuPacket { format, .. } => {
                    self.gpu_packet_format = Some(format);
                }
                _ => {
                    self.gpu_packet_format = None;
                    self.gpu_packet.clear();
                }
            }
        }
        Ok(())
    }

    /// Sets the list of binary GPU command-packet formats (4-byte FourCC tags) accepted by the
    /// host, and re-presents the current frame so the core can switch immediately between GPU
    /// packets and CPU RGBA pixels.
    ///
    /// # Errors
    /// Re-presenting the current frame failed.
    pub fn set_gpu_formats(&mut self, formats: &[[u8; 4]]) -> Result<(), String> {
        self.gpu_formats.clear();
        self.gpu_formats.extend_from_slice(formats);
        if let Some(fmt) = self.gpu_packet_format
            && !self.gpu_formats.contains(&fmt)
        {
            self.gpu_packet_format = None;
            self.gpu_packet.clear();
        }
        self.present()
    }

    /// Sets the host's physical viewport dimensions `(width, height)` for resolution-independent
    /// renderers (`0` in either axis clears it).
    pub fn set_viewport(&mut self, width: u32, height: u32) {
        self.viewport = (width > 0 && height > 0).then_some((width, height));
    }

    /// The latest binary GPU command packet (`(format, bytes)`), or `None` when the latest frame
    /// produced CPU RGBA8888 pixels.
    #[must_use]
    pub fn gpu_packet(&self) -> Option<([u8; 4], &[u8])> {
        self.gpu_packet_format.map(|format| (format, self.gpu_packet.as_slice()))
    }

    /// Delivers an asynchronous binary feedback payload from a host GPU packet renderer to the
    /// running core (such as a 1x framebuffer readback for CPU-readback effects).
    pub fn gpu_feedback(&mut self, format: [u8; 4], data: &[u8]) {
        self.session.gpu_feedback(format, data);
    }

    /// **Runs one frame** with what each player holds, and takes its picture. A paused game
    /// is stepped too: pausing is for those that read [`Library::call`]'s `info`.
    ///
    /// # Errors
    /// The game stopped, or had stopped: why, in words for the player.
    pub fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        if self.ended {
            return Err("the game has ended".into());
        }
        let was = self.session.stopped().is_some();
        let stepped = self.session.step(input).and_then(|()| self.present());
        match stepped {
            Ok(()) => {
                self.frames += 1;
                Ok(())
            }
            Err(why) => {
                if self.session.stopped().is_none() {
                    self.session.stop(why.clone());
                }
                if !was {
                    self.event(Event::Stopped(why.clone()));
                }
                Err(why)
            }
        }
    }

    /// The last picture: its size, and four bytes for each dot (red, green, blue and 255), the
    /// top row first.
    #[must_use]
    pub fn picture(&self) -> ((u32, u32), &[u8]) {
        (self.size, &self.memory)
    }

    /// The last frame's sound, left and right in turn.
    pub fn sound(&mut self) -> &[i16] {
        self.session.console().sound()
    }

    /// How many samples a second has for each side.
    pub fn sound_rate(&mut self) -> f64 {
        self.session.console().sound_rate()
    }

    /// How many frames a second has now.
    pub fn frame_rate(&mut self) -> f64 {
        self.session.console().frame_rate()
    }

    /// The picture's display aspect ratio (width / height), following the console's own shape,
    /// active widescreen override, or 4:3 for television consoles.
    pub fn aspect(&mut self) -> f64 {
        let square = self.session.console().square();
        let preferred = self.session.console().preferred_shape();
        self.session.emulator().first_shape_for(square, preferred)
    }

    /// What the game keeps by itself right now: its battery, or the first memory card.
    #[must_use]
    pub fn save_data(&self) -> Option<&[u8]> {
        self.session.own_save()
    }

    /// Puts another disc in, from a file that the host reads.
    ///
    /// # Errors
    /// Why not, in words for the player. Nothing changed then.
    pub fn insert_disc(&mut self, path: &std::path::Path) -> Result<(), String> {
        self.session.insert_disc(path)
    }

    /// Puts another disc in: the bytes of a `.chd`, for a game that was opened from bytes.
    ///
    /// # Errors
    /// Why not, in words for the player. Nothing changed then.
    pub fn insert_disc_bytes(&mut self, disc: Vec<u8>) -> Result<(), String> {
        self.session.insert_disc_bytes(disc)
    }

    /// Plays on from what [`Library::save_data`] gave before. Give it before the first step.
    pub fn load_save_data(&mut self, data: &[u8]) -> bool {
        let ok = self.session.load_own_save(data);
        if ok {
            let _ = self.present();
        }
        ok
    }

    /// Whether that changed since the last check or load, which this is one of.
    pub fn save_data_dirty(&mut self) -> bool {
        self.session.own_save_dirty()
    }

    /// Per-port memory card / Controller Pak save data (`port` in `0..PLAYERS`), if plugged in.
    #[must_use]
    pub fn card(&self, port: usize) -> Option<&[u8]> {
        self.session.card(port)
    }

    /// Loads per-port memory card / Controller Pak bytes (`port` in `0..PLAYERS`). Give it before
    /// the first step.
    pub fn load_card(&mut self, port: usize, data: &[u8]) -> bool {
        let ok = self.session.load_card(port, data);
        if ok {
            let _ = self.present();
        }
        ok
    }

    /// Whether [`Library::card`] for `port` changed since the last check or load.
    pub fn card_dirty(&mut self, port: usize) -> bool {
        self.session.card_dirty(port)
    }

    /// **The whole state, as bytes,** to go back to with [`Library::load`]: for rewind,
    /// run-ahead, a search or a test.
    ///
    /// # Errors
    /// It cannot be saved now.
    pub fn save(&mut self) -> Result<Vec<u8>, String> {
        self.session.console().save()
    }

    /// Goes on from a state that [`Library::save`] gave (or a packed `EMUFORG` `.state` slot
    /// file for the same emulator and game). One that cannot be used changes nothing.
    ///
    /// # Errors
    /// Why it cannot be used.
    pub fn load(&mut self, state: &[u8]) -> Result<(), String> {
        let raw = if state.starts_with(b"EMUFORG\x01") {
            forge_state::unpack(state, self.session.emulator().name, self.session.id())?
        } else {
            state
        };
        self.session.go_on_from(raw, None)?;
        self.session.stopped = None;
        self.present()
    }

    /// Tells the core which players are plugged in. The first one always is.
    pub fn plug(&mut self, plugged: [bool; PLAYERS]) {
        self.session.plug(plugged, false);
    }

    /// Sets mouse / light-gun / paddle pointer coordinates and buttons for subsequent frames.
    pub fn set_pointer(&mut self, pointer: crate::standalone::Pointer) {
        self.session.console().set_pointer(pointer);
    }

    /// **A control message** ([`crate::control`]): one call as JSON, and its answer as JSON.
    pub fn call(&mut self, call: &str) -> String {
        control::respond(call, |call| control::answer(self, call))
    }

    /// What happened since it was last asked, one event at a time, as JSON.
    pub fn next_event(&mut self) -> Option<String> {
        self.events.pop_front().map(|event| event.json().to_string())
    }

    /// Whether `quit` was called. The caller closes it then.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.ended
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        self.session.keep_saves();
    }
}

impl Control for Library {
    fn session(&self) -> &Session {
        &self.session
    }

    fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    fn has_app_settings(&self) -> bool {
        false
    }

    fn paused(&self) -> bool {
        self.paused || self.session.stopped().is_some()
    }

    fn frame(&self) -> u64 {
        self.frames
    }

    fn slot(&self) -> usize {
        0
    }

    fn pause(&mut self, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            self.event(if paused { Event::Paused } else { Event::Resumed });
        }
    }

    fn set(&mut self, setting: usize, value: i32) {
        for changed in self.session.set(setting, value) {
            let all = self.session.settings();
            if let Some(now) = all.into_iter().find(|s| s.index == changed.index) {
                self.event(Event::SettingChanged(now, changed.waits));
            }
        }
    }

    fn save_state(&mut self, to: &Target) -> Result<(), String> {
        #[cfg(not(target_family = "wasm"))]
        {
            match to {
                Target::Slot(slot) => {
                    let picture = (self.size, &self.memory[..]);
                    let (size, rgba) = (picture.0, picture.1.to_vec());
                    self.session.save_slot(*slot, (size, &rgba))?;
                }
                Target::Path(path) => self.session.save_file(path)?,
            }
            self.event(Event::StateSaved(to.clone()));
            Ok(())
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = to;
            Err("file savestate slots are not supported on WebAssembly; use emuforge_save".into())
        }
    }

    fn load_state(&mut self, from: &Target) -> Result<bool, String> {
        #[cfg(not(target_family = "wasm"))]
        {
            let differs = match from {
                Target::Slot(slot) => self.session.load_slot(*slot)?,
                Target::Path(path) => self.session.load_file(path)?,
            };
            self.session.stopped = None;
            self.present()?;
            self.event(Event::StateLoaded(from.clone()));
            Ok(differs)
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = from;
            Err("file savestate slots are not supported on WebAssembly; use emuforge_load".into())
        }
    }

    fn reset(&mut self, hard: bool) -> Result<ResetHow, String> {
        let how = if !hard && self.session.press_reset() {
            ResetHow::Button
        } else {
            match self.session.turn_on_again() {
                Ok(()) => ResetHow::Power,
                Err(NotOn::Still(why) | NotOn::Gone(why)) => return Err(why),
            }
        };
        self.event(Event::Reset(how));
        Ok(how)
    }

    fn picture(&self) -> ((u32, u32), Vec<u8>) {
        (self.size, self.memory.clone())
    }

    fn screenshot_file(&self) -> PathBuf {
        let session = &self.session;
        let name =
            format!("{}-{}-{:06}.png", session.emulator().name, session.short_id(), self.frames);
        session.paths().screenshots.join(name)
    }

    fn quit(&mut self) {
        if !self.ended {
            self.ended = true;
            self.session.keep_saves();
            self.event(Event::GameEnded);
        }
    }
}

/// What each player holds in a frame of [`check`]: the buttons go round, so that every one of
/// them is pressed, held and let go.
fn pattern(frame: u32, buttons: usize) -> [Input; PLAYERS] {
    let mut all = [Input::default(); PLAYERS];
    if buttons > 0 {
        let button = (frame / 8) as usize % buttons;
        all[0].buttons = u32::from(frame % 8 < 5) << button;
    }
    all
}

/// The pictures and sound of `frames` frames, each as a hash.
fn run(library: &mut Library, from: u32, frames: u32) -> Result<Vec<(u64, u64)>, String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let buttons = library.session.emulator().buttons.len();
    (from..from + frames)
        .map(|frame| {
            library.step(&pattern(frame, buttons))?;
            let mut picture = DefaultHasher::new();
            library.picture().hash(&mut picture);
            let mut sound = DefaultHasher::new();
            library.sound().hash(&mut sound);
            Ok((picture.finish(), sound.finish()))
        })
        .collect()
}

/// **Checks that a stepped core keeps to the interface,** with one of its games, and says what
/// was checked. `data_dir` is a folder of the test's own. A core's tests run it with a game that
/// can be in its repository, such as a test program; the test core's run it in forge.
///
/// - It opens, and has a picture, a frame rate and a sound rate at once.
/// - **The same state and input give the same pictures and sound,** after a state that was
///   saved is loaded, and in a second session in the same process.
/// - A state that is not one of its own is refused, and changes nothing.
/// - Every value of each of the core's settings can be set by a call.
/// - `hello`, `info`, `settings`, `controls`, `slots`, `paths` and `memory` answer, and each
///   region of memory can be read whole, and not past its end.
/// - A slot can be saved and loaded by calls, which say so as events.
///
/// # Errors
/// What it does not keep to.
pub fn check(core: Core, game: &Path, data_dir: &Path) -> Result<Vec<String>, String> {
    let mut checked = Vec::new();
    // The second session has a folder of its own, as a save that the first one kept would be
    // another start.
    let open = |folder: &Path| Library::open(core, game, folder, &Map::new()).map_err(|e| e.text);
    let mut library = open(&data_dir.join("first"))?;
    let ((w, h), rgba) = library.picture();
    if w == 0 || h == 0 || rgba.len() != (w * h * 4) as usize {
        return Err(format!("the first picture is {w} by {h} with {} bytes", rgba.len()));
    }
    if library.frame_rate() <= 0.0 || library.sound_rate() <= 0.0 {
        return Err("a frame rate or a sound rate is not above 0".into());
    }
    checked.push(format!("it opens, with a picture of {w} by {h}"));
    let first = run(&mut library, 0, 30)?;
    let state = library.save()?;
    let after = run(&mut library, 30, 60)?;
    library.load(&state)?;
    if run(&mut library, 30, 60)? != after {
        return Err("after a state was loaded, the same input gave other pictures or sound".into());
    }
    checked.push("a state that was loaded gives the same pictures and sound".into());
    let before = library.save()?;
    if library.load(b"not a state of any core").is_ok() {
        return Err("a state that is not its own was taken".into());
    }
    if library.save()? != before {
        return Err("a state that was refused changed the game".into());
    }
    checked.push("a state that is not its own is refused and changes nothing".into());
    let answer = |library: &mut Library, call: Value| -> Result<Value, String> {
        let text = library.call(&call.to_string());
        let answer: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        match answer.get("ok") {
            Some(ok) => Ok(ok.clone()),
            None => Err(format!("{call} was answered {text}")),
        }
    };
    let hello = answer(&mut library, serde_json::json!({"call": "hello"}))?;
    if hello["interface"] != control::INTERFACE || hello["emulator"]["name"] != core.emulator.name {
        return Err(format!("hello says {hello}"));
    }
    for call in ["info", "settings", "controls", "slots", "paths", "memory"] {
        answer(&mut library, serde_json::json!({ "call": call }))?;
    }
    checked.push("hello, info, settings, controls, slots, paths and memory answer".into());
    for setting in control::settings_of(&library) {
        let values: Vec<Value> = match setting.values {
            forge_menu::Values::Toggle => vec![true.into(), false.into()],
            forge_menu::Values::Choice(_) | forge_menu::Values::Files(_) => {
                setting.values.names().unwrap_or_default().into_iter().map(Value::from).collect()
            }
            forge_menu::Values::Range(first, last, step, _) => {
                (first..=last).step_by(step.max(1) as usize).map(Value::from).collect()
            }
        };
        for value in values.into_iter().chain([control::shown(setting.values, setting.default)]) {
            let call = serde_json::json!({"call": "set", "setting": setting.id, "value": value});
            answer(&mut library, call)?;
        }
    }
    checked.push("every value of every setting can be set".into());
    for region in library.session.memory() {
        let length = region.size.min(control::MOST_MEMORY);
        let read = serde_json::json!({
            "call": "read_memory", "region": region.name, "address": 0, "length": length
        });
        answer(&mut library, read)?;
        let past = serde_json::json!({
            "call": "read_memory", "region": region.name, "address": region.size, "length": 1
        });
        if answer(&mut library, past).is_ok() {
            return Err(format!("{} could be read past its end", region.name));
        }
    }
    checked.push(format!("{} regions of memory read", library.session.memory().len()));
    while library.next_event().is_some() {}
    answer(&mut library, serde_json::json!({"call": "save_state", "slot": 9}))?;
    answer(&mut library, serde_json::json!({"call": "load_state", "slot": 9}))?;
    let events: Vec<String> = std::iter::from_fn(|| library.next_event()).collect();
    let said = |name: &str| events.iter().any(|e| e.contains(&format!("\"event\":\"{name}\"")));
    if !said("state_saved") || !said("state_loaded") {
        return Err(format!("a slot's state was saved and loaded, and the events were {events:?}"));
    }
    checked.push("a slot is saved and loaded by calls, with their events".into());
    drop(library);
    let mut again = open(&data_dir.join("second"))?;
    if run(&mut again, 0, 30)? != first {
        return Err("a second session in the same process gave other pictures or sound".into());
    }
    checked.push("a second session in the same process gives the same frames".into());
    Ok(checked)
}
