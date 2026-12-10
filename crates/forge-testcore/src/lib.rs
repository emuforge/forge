//! **The test core:** a console that needs no game, with known pictures, sound, input, states,
//! saves and memory, for building and testing a front end, a program that controls a core, and
//! the interface itself ([cores and front
//! ends](https://github.com/emuforge/harness/blob/main/guides/frontends.md)). It is a stepped
//! core, and it is the same on every machine.
//!
//! - **A game** is any `.test` file, even an empty one: its bytes choose the seed, which the
//!   picture shows.
//! - **The picture** is 256 by 224. Its top left 16 by 16 dots have the number of the frame in
//!   their colour (red, green and blue are its low, middle and high bytes), and the eight squares
//!   beside it are white while their button is held. A white square moves with the D-pad, and a
//!   bar crosses the picture once each 256 frames. [`read`] reads a picture back, so that a front
//!   end's test can check that each frame was shown once, with the input that it was given.
//! - **The sound** is 48,000 pairs of samples a second, 800 a frame: a triangle at 440 Hz, or
//!   880 while `a` is held.
//! - **Its memory** (`ram`, 32 bytes) has the frame, the square's place, the sound's phase, how
//!   many times Start was pressed and the seed, as little-endian 32-bit numbers. Writing the
//!   place moves the square.
//! - **Its save** is how many times Start was pressed, and its state all of the memory.
//! - **Settings:** the background's colour (at once), the square's speed (at once), and a region
//!   that is used after a reset and makes the sound an octave lower.
//! - It has a reset button.
//!
//! Its library has emuforge's C API (`emuforge.h`), and its program is the standalone app.

use forge_app::standalone::{
    Button, Console, Core, Emulator, Input, Memory, Opens, PLAYERS, Setting, Start, Values,
};

/// The picture's size.
pub const WIDTH: u32 = 256;
/// The picture's size.
pub const HEIGHT: u32 = 224;
/// Pairs of samples a second.
pub const RATE: u32 = 48_000;
/// Frames a second.
pub const FPS: u32 = 60;
/// Pairs of samples a frame.
pub const SAMPLES: usize = (RATE / FPS) as usize;

/// The controller's buttons, in the order of their bits.
pub const BUTTONS: [Button; 8] = [
    Button { name: "up", pad: "up" },
    Button { name: "down", pad: "down" },
    Button { name: "left", pad: "left" },
    Button { name: "right", pad: "right" },
    Button { name: "a", pad: "south" },
    Button { name: "b", pad: "east" },
    Button { name: "select", pad: "select" },
    Button { name: "start", pad: "start" },
];

const COLOUR: usize = 0;
const SPEED: usize = 1;
const REGION: usize = 2;

const COLOURS: [[u8; 3]; 3] = [[20, 40, 120], [20, 100, 40], [120, 30, 30]];

/// Its settings.
pub static SETTINGS: [Setting; 3] = [
    Setting {
        name: "colour",
        label: "Colour",
        values: Values::Choice(&["Blue", "Green", "Red"]),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
    Setting {
        name: "speed",
        label: "Speed",
        values: Values::Range(1, 4, 1, ""),
        default: 1,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
    Setting {
        name: "region",
        label: "Region",
        values: Values::Choice(&["A", "B"]),
        default: 0,
        at_reset: true,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
];

/// What the test core is.
pub static EMULATOR: Emulator = Emulator {
    name: "forge-testcore",
    version: env!("CARGO_PKG_VERSION"),
    commit: option_env!("EMUFORGE_BUILD_COMMIT"),
    files: &["test"],
    buttons: &BUTTONS,
    own_screen: false,
    settings: &SETTINGS,
    help: "The test core: any .test file is a game. The arrows move the square.\n",
    load: TestCore::load,
};

/// The test core, as a front end takes it.
pub static CORE: Core = Core { emulator: &EMULATOR, opens: Opens::Files };

/// Its memory.
pub static MEMORY: [Memory; 1] = [Memory {
    name: "ram",
    size: 32,
    about: "frame, x, y, sound phase, Start presses, seed: little-endian 32-bit numbers",
}];

/// What the state has, and the memory: eight 32-bit numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Ram {
    frame: u32,
    x: u32,
    y: u32,
    phase: u32,
    presses: u32,
    seed: u32,
    /// What was held in the last frame, for the picture and for presses.
    held: u32,
    /// The region, as it was when the console was turned on.
    region: u32,
}

impl Ram {
    fn bytes(&self) -> [u8; 32] {
        let all = [
            self.frame,
            self.x,
            self.y,
            self.phase,
            self.presses,
            self.seed,
            self.held,
            self.region,
        ];
        let mut bytes = [0; 32];
        for (at, value) in all.iter().enumerate() {
            bytes[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    fn from_bytes(bytes: &[u8; 32]) -> Self {
        let word = |at: usize| {
            u32::from_le_bytes(bytes[at * 4..at * 4 + 4].try_into().unwrap_or_default())
        };
        Self {
            frame: word(0),
            x: word(1),
            y: word(2),
            phase: word(3),
            presses: word(4),
            seed: word(5),
            held: word(6),
            region: word(7),
        }
    }
}

/// The state's first bytes and version.
const MAGIC: &[u8; 8] = b"FTCORE01";

/// The test core, turned on.
pub struct TestCore {
    game: Vec<u8>,
    ram: Ram,
    colour: usize,
    speed: u32,
    battery: Vec<u8>,
    sound: Vec<i16>,
}

/// The seed of a game: FNV-1a of its bytes.
fn seed(game: &[u8]) -> u32 {
    game.iter().fold(0x811c_9dc5, |hash, &byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

impl TestCore {
    /// Turns it on with a game.
    ///
    /// # Errors
    /// Its save cannot be read, or is not one of its own.
    pub fn load(game: &[u8], start: &Start) -> Result<Box<dyn Console>, String> {
        let battery = start.battery(game)?.unwrap_or_else(|| vec![0; 4]);
        if battery.len() != 4 {
            return Err(start.wrong_save("it has 4 bytes"));
        }
        let settings = start.settings();
        let presses = u32::from_le_bytes(battery[..4].try_into().unwrap_or_default());
        let mut core = Self {
            game: game.to_vec(),
            ram: Ram {
                seed: seed(game),
                presses,
                region: settings[REGION] as u32,
                ..Ram::default()
            },
            colour: settings[COLOUR].clamp(0, 2) as usize,
            speed: settings[SPEED].clamp(1, 4) as u32,
            battery,
            sound: vec![0; SAMPLES * 2],
        };
        core.home();
        Ok(Box::new(core))
    }

    /// The square back in the middle, and the frame at 0.
    fn home(&mut self) {
        self.ram.frame = 0;
        self.ram.x = (WIDTH - 16) / 2;
        self.ram.y = (HEIGHT - 16) / 2;
    }
}

/// **The picture of a frame,** as the test core draws it, into `rgba`.
fn draw(ram: &Ram, colour: usize, rgba: &mut Vec<u8>) {
    let background = COLOURS[colour.min(2)];
    rgba.clear();
    rgba.reserve(WIDTH as usize * HEIGHT as usize * 4);
    let frame = ram.frame.to_le_bytes();
    let seed = ram.seed.to_le_bytes();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let pixel = if x < 16 && y < 16 {
                [frame[0], frame[1], frame[2]]
            } else if y < 16 && x < 16 + 16 * 8 {
                let button = (x - 16) / 16;
                let edge = (x - 16) % 16 == 0 || y == 0 || y == 15;
                match (edge, ram.held >> button & 1 != 0) {
                    (true, _) => [0, 0, 0],
                    (false, true) => [255, 255, 255],
                    (false, false) => [60, 60, 60],
                }
            } else if y < 16 {
                // The seed, as a colour to tell games apart.
                [seed[0], seed[1], seed[2]]
            } else if x >= ram.x && x < ram.x + 16 && y >= ram.y && y < ram.y + 16 {
                [255, 255, 255]
            } else if x == ram.frame % WIDTH {
                [0, 200, 200]
            } else {
                background
            };
            rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
    }
}

/// **What a picture of the test core says:** the frame's number and the buttons that were held,
/// or `None` when it is not one of its pictures. A front end's test reads what it showed with it.
#[must_use]
pub fn read((width, height): (u32, u32), rgba: &[u8]) -> Option<(u32, u8)> {
    if (width, height) != (WIDTH, HEIGHT) || rgba.len() != (WIDTH * HEIGHT * 4) as usize {
        return None;
    }
    let at = |x: u32, y: u32| &rgba[((y * WIDTH + x) * 4) as usize..][..3];
    let corner = at(8, 8);
    let frame = u32::from_le_bytes([corner[0], corner[1], corner[2], 0]);
    let mut buttons = 0;
    for button in 0..8 {
        match at(16 + button * 16 + 8, 8) {
            [255, 255, 255] => buttons |= 1 << button,
            [60, 60, 60] => {}
            _ => return None,
        }
    }
    Some((frame, buttons))
}

impl Console for TestCore {
    fn data(&self) -> Vec<u8> {
        self.game.clone()
    }

    fn about(&self) -> (&'static str, String) {
        ("Seed", format!("{:08x}", self.ram.seed))
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let held = input[0].buttons & 0xff;
        let pressed = held & !self.ram.held;
        let ram = &mut self.ram;
        let speed = self.speed;
        let step = |at: u32, less: bool, more: bool, most: u32| -> u32 {
            let at = if less { at.saturating_sub(speed) } else { at };
            if more { (at + speed).min(most) } else { at }
        };
        ram.x = step(ram.x, held & 4 != 0, held & 8 != 0, WIDTH - 16);
        ram.y = step(ram.y, held & 1 != 0, held & 2 != 0, HEIGHT - 16).max(16);
        if pressed & 0x80 != 0 {
            ram.presses = ram.presses.wrapping_add(1);
            self.battery = ram.presses.to_le_bytes().to_vec();
        }
        ram.held = held;
        // A triangle: its phase goes round once for each period.
        let hertz: u64 = if held & 0x10 != 0 { 880 } else { 440 } >> ram.region.min(1);
        let advance = ((hertz << 32) / u64::from(RATE)) as u32;
        for pair in self.sound.as_chunks_mut::<2>().0 {
            let rising = ram.phase < 0x8000_0000;
            let part = (ram.phase & 0x7fff_ffff) >> 15;
            let value = part as i32 - 0x8000;
            let value = (if rising { value } else { -value }) / 4;
            pair.fill(value as i16);
            ram.phase = ram.phase.wrapping_add(advance);
        }
        ram.frame = ram.frame.wrapping_add(1);
        Ok(())
    }

    fn draw(&mut self, rgba: &mut Vec<u8>) -> Result<(u32, u32), String> {
        draw(&self.ram, self.colour, rgba);
        Ok((WIDTH, HEIGHT))
    }

    fn reset(&mut self) -> bool {
        self.home();
        true
    }

    fn square(&self) -> f64 {
        f64::from(WIDTH) / f64::from(HEIGHT)
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        f64::from(RATE)
    }

    fn frame_rate(&self) -> f64 {
        f64::from(FPS)
    }

    fn set(&mut self, setting: usize, value: i32) {
        match setting {
            COLOUR => self.colour = value.clamp(0, 2) as usize,
            SPEED => self.speed = value.clamp(1, 4) as u32,
            _ => {}
        }
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        let mut state = MAGIC.to_vec();
        state.extend_from_slice(&self.ram.bytes());
        state.extend_from_slice(&[self.colour as u8, self.speed as u8]);
        Ok(state)
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        let ok = state.len() == MAGIC.len() + 34 && state.starts_with(MAGIC);
        if !ok {
            return Err("this is not a state of the test core".into());
        }
        let ram: &[u8; 32] = state[8..40].try_into().map_err(|_| "a short state")?;
        self.ram = Ram::from_bytes(ram);
        self.battery = self.ram.presses.to_le_bytes().to_vec();
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        Some(&self.battery)
    }

    fn load_battery(&mut self, kept: &[u8]) -> bool {
        let Ok(bytes) = <[u8; 4]>::try_from(kept) else {
            return false;
        };
        self.ram.presses = u32::from_le_bytes(bytes);
        self.battery = bytes.to_vec();
        true
    }

    fn memory(&self) -> &'static [Memory] {
        &MEMORY
    }

    fn read_memory(&mut self, region: usize, at: u64, into: &mut [u8]) -> Result<(), String> {
        let bytes = self.ram.bytes();
        let range = span(region, at, into.len())?;
        into.copy_from_slice(&bytes[range]);
        Ok(())
    }

    fn write_memory(&mut self, region: usize, at: u64, from: &[u8]) -> Result<(), String> {
        let mut bytes = self.ram.bytes();
        let range = span(region, at, from.len())?;
        bytes[range].copy_from_slice(from);
        self.ram = Ram::from_bytes(&bytes);
        self.ram.x = self.ram.x.min(WIDTH - 16);
        self.ram.y = self.ram.y.clamp(16, HEIGHT - 16);
        Ok(())
    }
}

/// Where a read or a write of `ram` is.
fn span(region: usize, at: u64, length: usize) -> Result<std::ops::Range<usize>, String> {
    let end = at.checked_add(length as u64).filter(|&end| end <= 32);
    match (region, end) {
        (0, Some(end)) => Ok(at as usize..end as usize),
        (0, None) => Err("ram has 32 bytes".into()),
        _ => Err("there is no such memory".into()),
    }
}

#[cfg(not(target_family = "wasm"))]
forge_c::export!(CORE);
#[cfg(target_family = "wasm")]
forge_wasm::export!(CORE);

#[cfg(test)]
mod tests;
