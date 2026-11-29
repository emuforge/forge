//! The part of libretro's interface that a core needs to run without a window. Both the base
//! and the port are run through it, so that they are measured alike. libretro's callbacks carry no context, so
//! their state is one static, and a process runs one core.

#![allow(static_mut_refs)]
// Each use is a call to or from a core through libretro's C interface.
#![allow(unsafe_code)]

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{CStr, CString, c_char, c_uint, c_void},
    io::Write as _,
    path::Path,
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

#[repr(C)]
struct SystemInfo {
    name: *const c_char,
    version: *const c_char,
    extensions: *const c_char,
    need_fullpath: bool,
    block_extract: bool,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Geometry {
    base_width: c_uint,
    base_height: c_uint,
    max_width: c_uint,
    max_height: c_uint,
    aspect: f32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AvInfo {
    geometry: Geometry,
    fps: f64,
    sample_rate: f64,
}
#[repr(C)]
struct GameInfo {
    path: *const c_char,
    data: *const c_void,
    size: usize,
    meta: *const c_char,
}
/// `retro_game_info_ext`: how a core takes a game from memory even though it asks for a path.
#[repr(C)]
struct GameInfoExt {
    full_path: *const c_char,
    archive_path: *const c_char,
    archive_file: *const c_char,
    dir: *const c_char,
    name: *const c_char,
    ext: *const c_char,
    meta: *const c_char,
    data: *const c_void,
    size: usize,
    file_in_archive: bool,
    persistent_data: bool,
}
#[repr(C)]
struct ContentOverride {
    extensions: *const c_char,
    need_fullpath: bool,
    persistent_data: bool,
}
#[repr(C)]
struct Variable {
    key: *const c_char,
    value: *const c_char,
}
#[repr(C)]
struct LogCallback {
    log: unsafe extern "C" fn(c_uint, *const c_char),
}

#[derive(Default, Clone)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u32>,
}

impl Picture {
    /// The width and height, and for each dot the order in which its colour first appears, all
    /// as 16 bits. So cores with different palettes can be compared.
    pub fn write_indices(&self, f: &mut impl std::io::Write) -> Res<()> {
        let mut seen = HashMap::new();
        let mut out = Vec::with_capacity(self.rgb.len() * 2 + 4);
        for size in [self.width, self.height] {
            out.extend(u16::try_from(size)?.to_le_bytes());
        }
        for &color in &self.rgb {
            let next = seen.len();
            let index = *seen.entry(color).or_insert(next);
            out.extend((index.min(0xffff) as u16).to_le_bytes());
        }
        f.write_all(&out)?;
        Ok(())
    }

    pub fn write_ppm(&self, path: &Path) -> Res<()> {
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        write!(f, "P6\n{} {}\n255\n", self.width, self.height)?;
        for p in &self.rgb {
            f.write_all(&p.to_be_bytes()[1..])?;
        }
        Ok(())
    }
}

struct State {
    dir: CString,
    format: c_uint,
    overrides: BTreeMap<String, CString>,
    defaults: BTreeMap<String, CString>,
    buttons: [u16; 2],
    capture: bool,
    sound: Option<Vec<i16>>,
    picture: Picture,
    av: AvInfo,
    /// The kind of file that the game is.
    kind: String,
    /// The core said it takes such files from memory (SET_CONTENT_INFO_OVERRIDE).
    memory_ok: bool,
    ext: Option<Box<GameInfoExt>>,
    verbose: bool,
}

static mut STATE: Option<State> = None;

/// SAFETY: one thread runs the core and its callbacks, and `Host::open` sets this first. No
/// reference from here is held across a call into the core.
fn state() -> &'static mut State {
    unsafe { STATE.as_mut().expect("the host is open") }
}

unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// The real callback is variadic. On x86-64 and ARM64 Linux the caller may pass more arguments
/// than we take, so only the format string is shown.
unsafe extern "C" fn log(level: c_uint, fmt: *const c_char) {
    if state().verbose {
        eprint!("[core {level}] {}", unsafe { text(fmt) });
    }
}

unsafe extern "C" fn environment(cmd: c_uint, data: *mut c_void) -> bool {
    let s = state();
    unsafe {
        match cmd & 0xffff {
            3 => *data.cast::<bool>() = true, // GET_CAN_DUPE
            9 | 31 => *data.cast::<*const c_char>() = s.dir.as_ptr(), // system and save folders
            10 => s.format = *data.cast::<c_uint>(), // SET_PIXEL_FORMAT
            15 => {
                // GET_VARIABLE
                let v = &mut *data.cast::<Variable>();
                let key = text(v.key);
                match s.overrides.get(&key).or_else(|| s.defaults.get(&key)) {
                    Some(x) => v.value = x.as_ptr(),
                    None => {
                        v.value = std::ptr::null();
                        return false;
                    }
                }
            }
            16 => {
                // SET_VARIABLES: "Description; first|second", and the first is the default
                let mut p = data.cast::<Variable>().cast_const();
                while !(*p).key.is_null() {
                    let (key, desc) = (text((*p).key), text((*p).value));
                    let values = desc.split_once("; ").map_or("", |x| x.1);
                    let first = values.split('|').next().unwrap_or("");
                    s.defaults.insert(key, CString::new(first).unwrap_or_default());
                    p = p.add(1);
                }
            }
            17 => *data.cast::<bool>() = false, // GET_VARIABLE_UPDATE
            27 => (*data.cast::<LogCallback>()).log = log,
            32 => s.av = *data.cast::<AvInfo>(),
            37 => s.av.geometry = *data.cast::<Geometry>(),
            47 => {
                // GET_AUDIO_VIDEO_ENABLE
                *data.cast::<c_uint>() = 3;
            }
            65 => {
                // SET_CONTENT_INFO_OVERRIDE; with no data it only asks whether we know it
                let mut p = data.cast::<ContentOverride>().cast_const();
                while !p.is_null() && !(*p).extensions.is_null() {
                    if text((*p).extensions).split('|').any(|e| e == s.kind) {
                        s.memory_ok = !(*p).need_fullpath;
                    }
                    p = p.add(1);
                }
            }
            66 => {
                // GET_GAME_INFO_EXT
                let Some(e) = &s.ext else { return false };
                *data.cast::<*const GameInfoExt>() = &**e;
            }
            // Version 0 of the options makes every core use SET_VARIABLES, read above.
            52 => *data.cast::<c_uint>() = 0,
            _ => return false,
        }
    }
    true
}

unsafe extern "C" fn video(data: *const c_void, width: c_uint, height: c_uint, pitch: usize) {
    let s = state();
    if data.is_null() || !s.capture {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    s.picture.width = w;
    s.picture.height = h;
    s.picture.rgb.clear();
    for y in 0..h {
        // SAFETY: the core gives `height` rows of `pitch` bytes.
        let row = unsafe { data.cast::<u8>().add(y * pitch) };
        for x in 0..w {
            let rgb = unsafe {
                match s.format {
                    1 => row.cast::<u32>().add(x).read_unaligned() & 0xff_ffff,
                    2 => {
                        let p = u32::from(row.cast::<u16>().add(x).read_unaligned());
                        ((p >> 11) << 19) | (((p >> 5) & 63) << 10) | ((p & 31) << 3)
                    }
                    _ => {
                        let p = u32::from(row.cast::<u16>().add(x).read_unaligned());
                        (((p >> 10) & 31) << 19) | (((p >> 5) & 31) << 11) | ((p & 31) << 3)
                    }
                }
            };
            s.picture.rgb.push(rgb);
        }
    }
}

unsafe extern "C" fn audio_one(left: i16, right: i16) {
    if let Some(sound) = &mut state().sound {
        sound.extend([left, right]);
    }
}
unsafe extern "C" fn audio_many(data: *const i16, frames: usize) -> usize {
    if let Some(sound) = &mut state().sound {
        // SAFETY: the core gives this many frames of two samples.
        sound.extend_from_slice(unsafe { std::slice::from_raw_parts(data, frames * 2) });
    }
    frames
}
unsafe extern "C" fn input_poll() {}
unsafe extern "C" fn input_state(port: c_uint, device: c_uint, _index: c_uint, id: c_uint) -> i16 {
    // Device 1 is the joypad; cores can add a subclass in the high bits.
    if port > 1 || device & 0xff != 1 {
        return 0;
    }
    let b = state().buttons[port as usize];
    match id {
        0..16 => i16::from(b >> id & 1 != 0),
        256 => b as i16, // the whole mask at once
        _ => 0,
    }
}

pub struct Host {
    lib: libloading::Library,
    run: unsafe extern "C" fn(),
    info: (String, String, String, bool),
    _rom: Vec<u8>,
    loaded: bool,
}

impl Host {
    pub fn open(
        core: &Path,
        dir: &Path,
        options: &[(String, String)],
        kind: &str,
        verbose: bool,
    ) -> Res<Self> {
        let dir = std::fs::canonicalize(dir)?;
        let mut overrides = BTreeMap::new();
        for (k, v) in options {
            overrides.insert(k.clone(), CString::new(v.as_str())?);
        }
        // SAFETY: nothing else runs yet.
        unsafe {
            STATE = Some(State {
                dir: CString::new(dir.to_string_lossy().as_bytes())?,
                format: 0,
                overrides,
                defaults: BTreeMap::new(),
                buttons: [0; 2],
                capture: false,
                sound: None,
                picture: Picture::default(),
                av: AvInfo::default(),
                kind: kind.to_owned(),
                memory_ok: false,
                ext: None,
                verbose,
            });
        }
        // SAFETY: the signatures are libretro's, and the order of the calls is the one it asks for.
        unsafe {
            let lib = libloading::Library::new(std::fs::canonicalize(core)?)?;
            macro_rules! set {
                ($name:literal, $ty:ty, $f:expr) => {
                    lib.get::<unsafe extern "C" fn($ty)>($name)?($f)
                };
            }
            type Env = unsafe extern "C" fn(c_uint, *mut c_void) -> bool;
            type Video = unsafe extern "C" fn(*const c_void, c_uint, c_uint, usize);
            type One = unsafe extern "C" fn(i16, i16);
            type Many = unsafe extern "C" fn(*const i16, usize) -> usize;
            type Poll = unsafe extern "C" fn();
            type Input = unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint) -> i16;
            set!(b"retro_set_environment", Env, environment);
            let mut i = std::mem::zeroed::<SystemInfo>();
            lib.get::<unsafe extern "C" fn(*mut SystemInfo)>(b"retro_get_system_info")?(&mut i);
            let info = (text(i.name), text(i.version), text(i.extensions), i.need_fullpath);
            lib.get::<unsafe extern "C" fn()>(b"retro_init")?();
            set!(b"retro_set_video_refresh", Video, video);
            set!(b"retro_set_audio_sample", One, audio_one);
            set!(b"retro_set_audio_sample_batch", Many, audio_many);
            set!(b"retro_set_input_poll", Poll, input_poll);
            set!(b"retro_set_input_state", Input, input_state);
            let run = *lib.get::<unsafe extern "C" fn()>(b"retro_run")?;
            Ok(Self { lib, run, info, _rom: vec![], loaded: false })
        }
    }

    pub fn load(&mut self, rom: &[u8]) -> Res<()> {
        if self.info.3 && !state().memory_ok {
            return Err("this core wants a file's path, and games are not copied to disk".into());
        }
        // Cores name saves and look for patches by this path. Nothing is there, and it is in the
        // core's own folder.
        let path =
            CString::new(format!("{}/game.{}", state().dir.to_string_lossy(), state().kind))?;
        self._rom = rom.to_vec();
        let game = GameInfo {
            path: path.as_ptr(),
            data: self._rom.as_ptr().cast(),
            size: self._rom.len(),
            meta: std::ptr::null(),
        };
        let none = std::ptr::null();
        let kind = CString::new(state().kind.as_str())?;
        state().ext = Some(Box::new(GameInfoExt {
            full_path: path.as_ptr(),
            archive_path: none,
            archive_file: none,
            dir: state().dir.as_ptr(),
            name: c"game".as_ptr(),
            ext: kind.as_ptr(),
            meta: none,
            data: game.data,
            size: game.size,
            file_in_archive: false,
            persistent_data: true,
        }));
        // SAFETY: the ROM and path outlive the call, and the ROM lives as long as the host.
        unsafe {
            let load = self
                .lib
                .get::<unsafe extern "C" fn(*const GameInfo) -> bool>(b"retro_load_game")?;
            if !load(&game) {
                return Err("the core refused the game".into());
            }
            self.loaded = true;
            state().ext = None; // it holds pointers that are only good while loading
            let mut av = AvInfo::default();
            self.lib.get::<unsafe extern "C" fn(*mut AvInfo)>(b"retro_get_system_av_info")?(
                &mut av,
            );
            state().av = av;
            self.lib
                .get::<unsafe extern "C" fn(c_uint, c_uint)>(b"retro_set_controller_port_device")?(
                0, 1,
            );
            self.lib
                .get::<unsafe extern "C" fn(c_uint, c_uint)>(b"retro_set_controller_port_device")?(
                1, 1,
            );
        }
        Ok(())
    }

    pub fn run(&mut self) {
        // SAFETY: a game is loaded.
        unsafe { (self.run)() }
    }
    pub fn set_buttons(&mut self, b: [u16; 2]) {
        state().buttons = b;
    }
    pub fn set_capture(&mut self, on: bool) {
        state().capture = on;
    }
    /// Keeps the sound from now on.
    pub fn keep_sound(&mut self) {
        state().sound = Some(Vec::new());
    }
    /// The sound that was kept: two samples for each moment.
    pub fn sound(&self) -> &[i16] {
        state().sound.as_deref().unwrap_or_default()
    }
    pub fn picture(&self) -> &Picture {
        &state().picture
    }
    pub fn name(&self) -> String {
        format!("{} {}", self.info.0, self.info.1.trim())
    }
    pub fn sample_rate(&self) -> f64 {
        state().av.sample_rate
    }

    /// The console's main memory, or nothing when the core does not give it out.
    pub fn system_ram(&self) -> Vec<u8> {
        // SAFETY: the core says how long the memory is.
        unsafe {
            let data =
                self.lib.get::<unsafe extern "C" fn(c_uint) -> *const u8>(b"retro_get_memory_data");
            let size =
                self.lib.get::<unsafe extern "C" fn(c_uint) -> usize>(b"retro_get_memory_size");
            match (data, size) {
                (Ok(d), Ok(n)) => {
                    let (p, n) = (d(2), n(2));
                    if p.is_null() { vec![] } else { std::slice::from_raw_parts(p, n).to_vec() }
                }
                _ => vec![],
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: the calls libretro asks for at the end.
        unsafe {
            if self.loaded
                && let Ok(f) = self.lib.get::<unsafe extern "C" fn()>(b"retro_unload_game")
            {
                f();
            }
            if let Ok(f) = self.lib.get::<unsafe extern "C" fn()>(b"retro_deinit") {
                f();
            }
        }
    }
}
