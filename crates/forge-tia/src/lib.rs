//! The Atari Television Interface Adapter (TIA).
//!
//! # Clocks and geometry
//!
//! - Master clock: 3.579545 MHz (NTSC) / 3.546894 MHz (PAL), 3 color clocks per 6507 CPU cycle.
//! - Each scanline is [`CLOCKS_PER_LINE`] (228) color clocks: [`HBLANK_CLOCKS`] (68) clocks of
//!   horizontal blank followed by [`VISIBLE_WIDTH`] (160) visible color clocks.
//! - Frames are software-controlled via `VSYNC` (`$00`). A falling edge on `VSYNC` bit 1 after at
//!   least one scanline of active `VSYNC` completes a frame; a safety cap prevents runaway frames
//!   in broken programs.
//! - Audio ticks twice per scanline (every [`AUDIO_DIVIDER`] = 114 color clocks).
//!
//! # Performance design
//!
//! Atari 2600 games race the beam and write TIA registers mid-scanline, so per-dot rendering is
//! kept branch-light using small L1-resident lookup tables (`PLAYER_MASK`, `MISSILE_MASK`,
//! `COLLISION_LUT`, `COLOR_SLOT`) and a fast blank-span skip when no foreground object is active.
#![forbid(unsafe_code)]

pub mod audio;
pub mod palette;
mod state;
#[cfg(test)]
mod tests;

use audio::{Channel, mix_sample};

/// Color clocks per scanline (68 HBLANK + 160 visible).
pub const CLOCKS_PER_LINE: u16 = 228;
/// Horizontal blank duration in color clocks (`0..68`).
pub const HBLANK_CLOCKS: u16 = 68;
/// Visible horizontal width in color clocks (`68..228`).
pub const VISIBLE_WIDTH: usize = 160;
/// Color clocks per audio sample (`228 / 2 = 114`).
pub const AUDIO_DIVIDER: u16 = 114;

/// Output framebuffer height for NTSC (scanlines `32..252` after `VSYNC` ends).
pub const NTSC_HEIGHT: usize = 220;
/// First scanline after `VSYNC` ends captured into the NTSC framebuffer.
pub const NTSC_START_LINE: u16 = 32;
/// Output framebuffer height for PAL (scanlines `42..298` after `VSYNC` ends).
pub const PAL_HEIGHT: usize = 256;
/// First scanline after `VSYNC` ends captured into the PAL framebuffer.
pub const PAL_START_LINE: u16 = 42;
/// Maximum framebuffer height across video standards.
pub const MAX_HEIGHT: usize = PAL_HEIGHT;
/// Maximum audio samples buffered per frame (enough for 360+ scanlines).
pub const MAX_AUDIO_SAMPLES: usize = 1024;

/// Video timing standard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoStandard {
    /// NTSC (~59.92 Hz, 262 nominal lines, 3.579545 MHz color clock).
    #[default]
    Ntsc,
    /// PAL (~49.86 Hz, 312 nominal lines, 3.546894 MHz color clock).
    Pal,
}

impl VideoStandard {
    /// Color clock frequency in Hz.
    #[must_use]
    pub const fn color_clock_hz(self) -> f64 {
        match self {
            Self::Ntsc => 3_579_545.0,
            Self::Pal => 3_546_894.0,
        }
    }

    /// Native TIA audio sample rate (`color_clock / 114`).
    #[must_use]
    pub const fn audio_hz(self) -> f64 {
        self.color_clock_hz() / AUDIO_DIVIDER as f64
    }

    /// Nominal scanlines per frame.
    #[must_use]
    pub const fn nominal_lines(self) -> u16 {
        match self {
            Self::Ntsc => 262,
            Self::Pal => 312,
        }
    }

    /// Nominal frame rate in Hz.
    #[must_use]
    pub const fn frame_rate(self) -> f64 {
        self.color_clock_hz() / (CLOCKS_PER_LINE as f64 * self.nominal_lines() as f64)
    }

    /// Visible output height in scanlines.
    #[must_use]
    pub const fn height(self) -> usize {
        match self {
            Self::Ntsc => NTSC_HEIGHT,
            Self::Pal => PAL_HEIGHT,
        }
    }

    /// First scanline after `VSYNC` ends captured into the framebuffer.
    #[must_use]
    pub const fn start_line(self) -> u16 {
        match self {
            Self::Ntsc => NTSC_START_LINE,
            Self::Pal => PAL_START_LINE,
        }
    }

    /// Safety cap on scanlines per frame when a game fails to toggle `VSYNC`.
    #[must_use]
    pub const fn max_lines(self) -> u16 {
        match self {
            Self::Ntsc => 300,
            Self::Pal => 350,
        }
    }
}

/// TIA input pin state provided by the console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TiaInputs {
    /// Player 0 fire button pressed (`INPT4` active low).
    pub fire0: bool,
    /// Player 1 fire button pressed (`INPT5` active low).
    pub fire1: bool,
    /// Paddle capacitor charge thresholds in scanlines (`0..=255`) for `INPT0..INPT3`.
    /// When `None`, the input is open (reads low while grounded, high after dump ends).
    pub paddles: [Option<u16>; 4],
}

/// Precomputed bitmask `[nusiz_mode 0..8][phase 0..160]` for player rendering.
///
/// Value is `1 << bit` (where bit 0 is the leftmost pixel of the player) or `0` when no copy is
/// active at that phase. Modes 5 (2x) and 7 (4x) include the real TIA's +1 clock start-decode
/// delay (Andrew Towers, *TIA Hardware Notes*).
const PLAYER_MASK: [[u8; 160]; 8] = {
    let mut table = [[0u8; 160]; 8];
    let mut mode = 0usize;
    while mode < 8 {
        match mode {
            0 => {
                // 1 copy, 1x
                let mut i = 0;
                while i < 8 {
                    table[mode][i] = 1 << i;
                    i += 1;
                }
            }
            1 => {
                // 2 copies close (0, 16)
                let mut i = 0;
                while i < 8 {
                    table[mode][i] = 1 << i;
                    table[mode][16 + i] = 1 << i;
                    i += 1;
                }
            }
            2 => {
                // 2 copies medium (0, 32)
                let mut i = 0;
                while i < 8 {
                    table[mode][i] = 1 << i;
                    table[mode][32 + i] = 1 << i;
                    i += 1;
                }
            }
            3 => {
                // 3 copies close (0, 16, 32)
                let mut i = 0;
                while i < 8 {
                    table[mode][i] = 1 << i;
                    table[mode][16 + i] = 1 << i;
                    table[mode][32 + i] = 1 << i;
                    i += 1;
                }
            }
            4 => {
                // 2 copies wide (0, 64)
                let mut i = 0;
                while i < 8 {
                    table[mode][i] = 1 << i;
                    table[mode][64 + i] = 1 << i;
                    i += 1;
                }
            }
            5 => {
                // 1 copy, 2x width (+1 clock start-decode delay)
                let mut i = 0;
                while i < 16 {
                    table[mode][1 + i] = 1 << (i >> 1);
                    i += 1;
                }
            }
            6 => {
                // 3 copies medium (0, 32, 64)
                let mut i = 0;
                while i < 8 {
                    table[mode][i] = 1 << i;
                    table[mode][32 + i] = 1 << i;
                    table[mode][64 + i] = 1 << i;
                    i += 1;
                }
            }
            _ => {
                // 7: 1 copy, 4x width (+1 clock start-decode delay)
                let mut i = 0;
                while i < 32 {
                    table[mode][1 + i] = 1 << (i >> 2);
                    i += 1;
                }
            }
        }
        mode += 1;
    }
    table
};

/// Precomputed mask `[cfg 0..32][phase 0..160]` for missile rendering.
///
/// `cfg = ((nusiz & 0x30) >> 1) | (nusiz & 0x07)`: top 2 bits select width (`1, 2, 4, 8`),
/// bottom 3 bits select copy pattern (`0..7`; modes 5 and 7 have 1 copy).
const MISSILE_MASK: [[u8; 160]; 32] = {
    let mut table = [[0u8; 160]; 32];
    let mut cfg = 0usize;
    while cfg < 32 {
        let width = 1usize << (cfg >> 3);
        let mode = cfg & 7;
        let mut i = 0;
        while i < width {
            table[cfg][i] = 1;
            if mode == 1 || mode == 3 {
                table[cfg][16 + i] = 1;
            }
            if mode == 2 || mode == 3 || mode == 6 {
                table[cfg][32 + i] = 1;
            }
            if mode == 4 || mode == 6 {
                table[cfg][64 + i] = 1;
            }
            i += 1;
        }
        cfg += 1;
    }
    table
};

/// Collision bit positions in `Tia::collisions` (`u16`), matching the 8 read registers `$00..$07`.
///
/// Each pair occupies two bits: `reg * 2` = bit 6 of that register, `reg * 2 + 1` = bit 7.
const CX_M0_P0: u16 = 1 << 0; // $00 bit 6
const CX_M0_P1: u16 = 1 << 1; // $00 bit 7
const CX_M1_P1: u16 = 1 << 2; // $01 bit 6
const CX_M1_P0: u16 = 1 << 3; // $01 bit 7
const CX_P0_BL: u16 = 1 << 4; // $02 bit 6
const CX_P0_PF: u16 = 1 << 5; // $02 bit 7
const CX_P1_BL: u16 = 1 << 6; // $03 bit 6
const CX_P1_PF: u16 = 1 << 7; // $03 bit 7
const CX_M0_BL: u16 = 1 << 8; // $04 bit 6
const CX_M0_PF: u16 = 1 << 9; // $04 bit 7
const CX_M1_BL: u16 = 1 << 10; // $05 bit 6
const CX_M1_PF: u16 = 1 << 11; // $05 bit 7
const CX_BL_PF: u16 = 1 << 13; // $06 bit 7 (bit 6 unused)
const CX_M0_M1: u16 = 1 << 14; // $07 bit 6
const CX_P0_P1: u16 = 1 << 15; // $07 bit 7

/// Object active bit positions in the 6-bit pixel mask.
const BIT_P0: usize = 1 << 0;
const BIT_P1: usize = 1 << 1;
const BIT_M0: usize = 1 << 2;
const BIT_M1: usize = 1 << 3;
const BIT_PF: usize = 1 << 4;
const BIT_BL: usize = 1 << 5;

/// Precomputed 64-entry collision bitmask table indexed by the 6-bit active-object mask.
const COLLISION_LUT: [u16; 64] = {
    let mut table = [0u16; 64];
    let mut m = 0usize;
    while m < 64 {
        let p0 = (m & BIT_P0) != 0;
        let p1 = (m & BIT_P1) != 0;
        let m0 = (m & BIT_M0) != 0;
        let m1 = (m & BIT_M1) != 0;
        let pf = (m & BIT_PF) != 0;
        let bl = (m & BIT_BL) != 0;
        let mut c = 0u16;
        if m0 && p1 {
            c |= CX_M0_P1;
        }
        if m0 && p0 {
            c |= CX_M0_P0;
        }
        if m1 && p0 {
            c |= CX_M1_P0;
        }
        if m1 && p1 {
            c |= CX_M1_P1;
        }
        if p0 && pf {
            c |= CX_P0_PF;
        }
        if p0 && bl {
            c |= CX_P0_BL;
        }
        if p1 && pf {
            c |= CX_P1_PF;
        }
        if p1 && bl {
            c |= CX_P1_BL;
        }
        if m0 && pf {
            c |= CX_M0_PF;
        }
        if m0 && bl {
            c |= CX_M0_BL;
        }
        if m1 && pf {
            c |= CX_M1_PF;
        }
        if m1 && bl {
            c |= CX_M1_BL;
        }
        if bl && pf {
            c |= CX_BL_PF;
        }
        if p0 && p1 {
            c |= CX_P0_P1;
        }
        if m0 && m1 {
            c |= CX_M0_M1;
        }
        table[m] = c;
        m += 1;
    }
    table
};

/// Color register slot selected for each priority mode (`0..4`) and 6-bit object mask (`0..64`).
///
/// Slot indices into `Tia::colors`: `0` = `COLUBK`, `1` = `COLUPF`, `2` = `COLUP0`, `3` = `COLUP1`.
/// Priority modes:
/// - `0`: normal (`P0/M0 > P1/M1 > PF/BL > BK`)
/// - `1`: playfield priority (`PF/BL > P0/M0 > P1/M1 > BK`)
/// - `2`: score mode left half (`P0/M0 > P1/M1 > PF(COLUP0)/BL(COLUPF) > BK`)
/// - `3`: score mode right half (`P0/M0 > P1/M1 > PF(COLUP1)/BL(COLUPF) > BK`)
const COLOR_SLOT: [[u8; 64]; 4] = {
    let mut table = [[0u8; 64]; 4];
    let mut mode = 0usize;
    while mode < 4 {
        let mut m = 0usize;
        while m < 64 {
            let p0m0 = (m & (BIT_P0 | BIT_M0)) != 0;
            let p1m1 = (m & (BIT_P1 | BIT_M1)) != 0;
            let pf = (m & BIT_PF) != 0;
            let bl = (m & BIT_BL) != 0;
            let slot = match mode {
                1 => {
                    if pf || bl {
                        1
                    } else if p0m0 {
                        2
                    } else if p1m1 {
                        3
                    } else {
                        0
                    }
                }
                2 => {
                    if p0m0 {
                        2
                    } else if p1m1 {
                        3
                    } else if pf {
                        2
                    } else if bl {
                        1
                    } else {
                        0
                    }
                }
                3 => {
                    if p0m0 {
                        2
                    } else if p1m1 || pf {
                        3
                    } else if bl {
                        1
                    } else {
                        0
                    }
                }
                _ => {
                    if p0m0 {
                        2
                    } else if p1m1 {
                        3
                    } else if pf || bl {
                        1
                    } else {
                        0
                    }
                }
            };
            table[mode][m] = slot;
            m += 1;
        }
        mode += 1;
    }
    table
};

/// The Atari TIA chip.
#[derive(Clone, Debug)]
pub struct Tia {
    /// Video timing standard (NTSC or PAL).
    pub standard: VideoStandard,
    /// Skip framebuffer writes (collisions and audio still run identically).
    pub headless: bool,

    // --- Beam position and frame sync ---
    /// Current color clock within the scanline (`0..228`).
    hpos: u16,
    /// Scanlines elapsed since the last `VSYNC` end.
    scanline: u16,
    /// Total color clocks elapsed since power on.
    clocks: u64,
    /// `VSYNC` bit 1 active.
    vsync: bool,
    /// Scanlines seen while `vsync` has been continuously active.
    vsync_lines: u16,
    /// Set when a frame boundary was just crossed; cleared by the console after reading a frame.
    frame_ready: bool,
    /// `VBLANK` register (`$01`): bit 1 = blank video, bit 6 = latch INPT4/5, bit 7 = dump pots.
    vblank: u8,
    /// `WSYNC` latch: pulls 6507 `/RDY` low until `hpos` wraps to `0`.
    wsync: bool,

    // --- Colors: [COLUBK, COLUPF, COLUP0, COLUP1] (7-bit indices `0..128`) ---
    colors: [u8; 4],

    // --- Playfield ---
    pf0: u8,
    pf1: u8,
    pf2: u8,
    /// `CTRLPF` register (`$0A`).
    ctrlpf: u8,
    /// Precomputed 40-bit playfield line (bit `i` = visible block `i*4..i*4+4`).
    pf_line: u64,
    /// Pending `pf_line` value waiting for the 2-clock TIA playfield write delay.
    pf_pending_line: u64,
    /// Color clocks remaining until `pf_pending_line` commits to `pf_line` (`0` = none pending).
    pf_delay: u8,
    /// Playfield bit latched on each 4-clock boundary during visible display.
    pf_latched: u8,

    // --- Players ---
    grp0: u8,
    grp0_old: u8,
    grp1: u8,
    grp1_old: u8,
    vdelp0: bool,
    vdelp1: bool,
    refp0: bool,
    refp1: bool,
    nusiz0: u8,
    nusiz1: u8,
    /// Effective player 0 bit pattern (bit 0 = leftmost pixel, already accounting for VDEL & REF).
    p0_eff: u8,
    /// Effective player 1 bit pattern.
    p1_eff: u8,
    /// Player 0 horizontal phase counter (`0..160`).
    p0_pos: u8,
    /// Player 1 horizontal phase counter (`0..160`).
    p1_pos: u8,

    // --- Missiles ---
    enam0: bool,
    enam1: bool,
    resmp0: bool,
    resmp1: bool,
    m0_pos: u8,
    m1_pos: u8,

    // --- Ball ---
    enabl: bool,
    enabl_old: bool,
    vdelbl: bool,
    bl_pos: u8,

    // --- Horizontal motion (HMOVE) ---
    /// Motion registers (`$20..$24`), stored as raw upper 4 bits (`0..16`), order: P0, P1, M0, M1, BL.
    hm: [u8; 5],
    /// Extended HBLANK (8 extra clocks, `68..76`) active on this scanline after an HBLANK `HMOVE`.
    hmove_blank: bool,
    /// Extra HMOVE clock phase active (`0` = idle; `1..=64` = stepping extra clocks every 4 clocks).
    hmove_counter: u8,
    /// Per-object HMOVE latch bits (bit `i` = object `i` is still receiving extra HMOVE clocks).
    hmove_latches: u8,

    // --- Collisions ---
    /// Packed 15 collision bits (`COLLISION_LUT`).
    collisions: u16,

    // --- Inputs ---
    /// Latched fire button states (`true` = high/released, `false` = low/pressed) when `VBLANK.6` set.
    inpt4_latch: bool,
    inpt5_latch: bool,
    /// Scanlines elapsed since `VBLANK.7` (paddle dump) was cleared.
    paddle_lines: u16,
    /// External input snapshot.
    inputs: TiaInputs,

    // --- Audio ---
    /// Two polynomial audio channels.
    pub channels: [Channel; 2],
    /// Audio buffer for the current frame (`i16` mono samples at `audio_hz`).
    audio_buf: Vec<i16>,

    // --- Video output ---
    /// Palette-index framebuffer (`VISIBLE_WIDTH * MAX_HEIGHT`, 1 byte per dot, values `0..128`).
    frame_buf: Vec<u8>,
}

impl Tia {
    /// Creates a TIA at power on for the given video standard.
    #[must_use]
    pub fn new(standard: VideoStandard) -> Self {
        Self {
            standard,
            headless: false,
            hpos: 0,
            scanline: 0,
            clocks: 0,
            vsync: false,
            vsync_lines: 0,
            frame_ready: false,
            vblank: 0,
            wsync: false,
            colors: [0; 4],
            pf0: 0,
            pf1: 0,
            pf2: 0,
            ctrlpf: 0,
            pf_line: 0,
            pf_pending_line: 0,
            pf_delay: 0,
            pf_latched: 0,
            grp0: 0,
            grp0_old: 0,
            grp1: 0,
            grp1_old: 0,
            vdelp0: false,
            vdelp1: false,
            refp0: false,
            refp1: false,
            nusiz0: 0,
            nusiz1: 0,
            p0_eff: 0,
            p1_eff: 0,
            p0_pos: 0,
            p1_pos: 0,
            enam0: false,
            enam1: false,
            resmp0: false,
            resmp1: false,
            m0_pos: 0,
            m1_pos: 0,
            enabl: false,
            enabl_old: false,
            vdelbl: false,
            bl_pos: 0,
            hm: [0; 5],
            hmove_blank: false,
            hmove_counter: 0,
            hmove_latches: 0,
            collisions: 0,
            inpt4_latch: true,
            inpt5_latch: true,
            paddle_lines: 0,
            inputs: TiaInputs::default(),
            channels: [Channel::new(), Channel::new()],
            audio_buf: Vec::with_capacity(MAX_AUDIO_SAMPLES),
            frame_buf: vec![0; VISIBLE_WIDTH * MAX_HEIGHT],
        }
    }

    /// Resets the TIA registers and beam state while preserving `standard` and `headless`.
    pub fn reset(&mut self) {
        let standard = self.standard;
        let headless = self.headless;
        *self = Self::new(standard);
        self.headless = headless;
    }

    /// Updates external input pins (fire buttons and paddles).
    #[inline]
    pub fn set_inputs(&mut self, inputs: TiaInputs) {
        self.inputs = inputs;
        if (self.vblank & 0x40) != 0 {
            if inputs.fire0 {
                self.inpt4_latch = false;
            }
            if inputs.fire1 {
                self.inpt5_latch = false;
            }
        }
    }

    /// Whether `WSYNC` is currently halting the 6507 on its next read cycle.
    #[inline(always)]
    #[must_use]
    pub fn wsync(&self) -> bool {
        self.wsync
    }

    /// Total color clocks elapsed since power on.
    #[inline]
    #[must_use]
    pub fn clocks(&self) -> u64 {
        self.clocks
    }

    /// Current color clock within the scanline (`0..228`).
    #[inline]
    #[must_use]
    pub fn hpos(&self) -> u16 {
        self.hpos
    }

    /// Current scanline since `VSYNC` ended.
    #[inline]
    #[must_use]
    pub fn scanline(&self) -> u16 {
        self.scanline
    }

    /// Returns `true` if a frame boundary was reached since the last [`Tia::take_frame_ready`].
    #[inline]
    #[must_use]
    pub fn frame_ready(&self) -> bool {
        self.frame_ready
    }

    /// Clears and returns the frame-ready flag.
    #[inline]
    pub fn take_frame_ready(&mut self) -> bool {
        let r = self.frame_ready;
        self.frame_ready = false;
        r
    }

    /// Active framebuffer slice (`VISIBLE_WIDTH * standard.height()` palette indices `0..128`).
    #[inline]
    #[must_use]
    pub fn picture(&self) -> &[u8] {
        &self.frame_buf[..VISIBLE_WIDTH * self.standard.height()]
    }

    /// Audio samples generated during the current frame.
    #[inline]
    #[must_use]
    pub fn audio(&self) -> &[i16] {
        &self.audio_buf
    }

    /// Clears the audio buffer at the start of a new frame.
    #[inline]
    pub fn clear_audio(&mut self) {
        self.audio_buf.clear();
    }

    /// Clears the framebuffer at the start of a new frame (used when a game produces fewer lines
    /// than the display window so stale lines never linger).
    pub fn clear_picture(&mut self) {
        if !self.headless {
            self.frame_buf[..VISIBLE_WIDTH * self.standard.height()].fill(0);
        }
    }

    /// Advances the TIA through a `WSYNC` halt to color clock `0` of the next scanline, returning
    /// the number of **CPU cycles** elapsed (always a multiple of 1, since `228 - hpos` is a
    /// multiple of 3 when aligned to CPU cycles).
    #[inline]
    pub fn step_wsync(&mut self) -> u32 {
        self.wsync = false;
        if self.hpos == 0 {
            return 0;
        }
        let rem = CLOCKS_PER_LINE - self.hpos;
        self.step_clocks(u32::from(rem));
        u32::from(rem / 3)
    }

    /// Advances ONLY the TIA's two audio channels (used by the Atari 7800 in MARIA video mode,
    /// where MARIA owns the screen and TIA only supplies sound).
    #[inline]
    pub fn step_audio_only(&mut self, color_clocks: u16) {
        let mut left = color_clocks;
        while left > 0 {
            let next_audio = if self.hpos < AUDIO_DIVIDER {
                AUDIO_DIVIDER - self.hpos
            } else {
                CLOCKS_PER_LINE - self.hpos
            };
            let chunk = left.min(next_audio);
            self.hpos += chunk;
            self.clocks += u64::from(chunk);
            left -= chunk;
            if self.hpos == AUDIO_DIVIDER || self.hpos == CLOCKS_PER_LINE {
                if self.hpos == CLOCKS_PER_LINE {
                    self.hpos = 0;
                }
                self.tick_audio();
            }
        }
    }

    /// Advances the TIA by `count` color clocks (normally `3` per 6507 CPU cycle, or batched
    /// across cycles that do not access the TIA).
    #[inline]
    pub fn step_clocks(&mut self, mut count: u32) {
        while count > 0 {
            // Tick audio when entering clock 0 or clock 114.
            if self.hpos == 0 || self.hpos == AUDIO_DIVIDER {
                self.tick_audio();
            }

            // Apply any pending playfield write delay.
            if self.pf_delay > 0 {
                self.pf_delay -= 1;
                if self.pf_delay == 0 {
                    self.pf_line = self.pf_pending_line;
                }
            }

            // Fast span when no playfield write is pending and no HMOVE extra-clocking is active.
            if self.pf_delay == 0 && self.hmove_counter == 0 {
                let next_stop =
                    if self.hpos < AUDIO_DIVIDER { AUDIO_DIVIDER } else { CLOCKS_PER_LINE };
                let vis_start = if self.hmove_blank { HBLANK_CLOCKS + 8 } else { HBLANK_CLOCKS };

                // Fast HBLANK skip: neither pixels nor collisions occur before `vis_start`.
                if self.hpos < vis_start {
                    let until = vis_start.min(next_stop);
                    let skip = count.min(u32::from(until - self.hpos)) as u16;
                    if !self.headless && self.hpos >= HBLANK_CLOCKS {
                        // Extended HMOVE blank (`68..76`) draws black (color 0).
                        self.fill_span(self.hpos - HBLANK_CLOCKS, skip, 0);
                    }
                    self.hpos += skip;
                    self.clocks += u64::from(skip);
                    count -= u32::from(skip);
                    if self.hpos == CLOCKS_PER_LINE {
                        self.finish_scanline();
                    }
                    continue;
                }

                // Fast VBLANK skip: video blanked and collisions disabled, but object horizontal
                // counters STILL advance across the 160 visible clocks!
                if (self.vblank & 0x02) != 0 {
                    let skip = count.min(u32::from(next_stop - self.hpos)) as u16;
                    if !self.headless {
                        self.fill_span(self.hpos - HBLANK_CLOCKS, skip, 0);
                    }
                    self.advance_objects(skip as u8);
                    self.hpos += skip;
                    self.clocks += u64::from(skip);
                    count -= u32::from(skip);
                    if self.hpos == CLOCKS_PER_LINE {
                        self.finish_scanline();
                    }
                    continue;
                }

                // Fast empty-foreground span: if no object or playfield (including the latched
                // 4-clock playfield pixel) is active, draw COLUBK.
                if self.pf_line == 0
                    && self.pf_latched == 0
                    && self.p0_eff == 0
                    && self.p1_eff == 0
                    && !self.enam0
                    && !self.enam1
                    && !self.ball_enabled()
                {
                    let skip = count.min(u32::from(next_stop - self.hpos)) as u16;
                    if !self.headless {
                        self.fill_span(self.hpos - HBLANK_CLOCKS, skip, self.colors[0]);
                    }
                    self.advance_objects(skip as u8);
                    self.hpos += skip;
                    self.clocks += u64::from(skip);
                    count -= u32::from(skip);
                    if self.hpos == CLOCKS_PER_LINE {
                        self.finish_scanline();
                    }
                    continue;
                }

                // Hoisted active visible span: no HMOVE extra-clocking, no pending PF write,
                // no VBLANK, and already past HBLANK. Runs up to `next_stop` in a tight loop
                // with LUT references, object positions, and the framebuffer row in registers.
                let span = count.min(u32::from(next_stop - self.hpos)) as u16;
                self.render_visible_span(span);
                count -= u32::from(span);
                continue;
            }

            // Single color-clock exact step.
            self.step_one_clock();
            count -= 1;
        }
    }

    /// Renders `span` active visible color clocks (`pf_delay == 0`, `hmove_counter == 0`,
    /// `hpos >= vis_start`, `vblank.1 == 0`, and no audio/line boundary inside `0..span`).
    #[inline]
    fn render_visible_span(&mut self, span: u16) {
        let x0 = usize::from(self.hpos - HBLANK_CLOCKS);
        let x_end = x0 + usize::from(span);
        let p0_table = &PLAYER_MASK[usize::from(self.nusiz0 & 7)];
        let p1_table = &PLAYER_MASK[usize::from(self.nusiz1 & 7)];
        let m0_table = &MISSILE_MASK[missile_cfg(self.nusiz0)];
        let m1_table = &MISSILE_MASK[missile_cfg(self.nusiz1)];
        let p0_eff = self.p0_eff;
        let p1_eff = self.p1_eff;
        let m0_on = self.enam0 && !self.resmp0;
        let m1_on = self.enam1 && !self.resmp1;
        let bl_on = self.ball_enabled();
        let bl_w = self.ball_width();
        let pf_line = self.pf_line;
        let colors = self.colors;
        let pfp = (self.ctrlpf & 0x04) != 0;
        let score = (self.ctrlpf & 0x02) != 0;

        let mut p0 = self.p0_pos;
        let mut p1 = self.p1_pos;
        let mut m0 = self.m0_pos;
        let mut m1 = self.m1_pos;
        let mut bl = self.bl_pos;
        let mut pf_latched = self.pf_latched;
        let mut coll = self.collisions;

        let row = if !self.headless && self.scanline >= self.standard.start_line() {
            let y = usize::from(self.scanline - self.standard.start_line());
            if y < self.standard.height() {
                let base = y * VISIBLE_WIDTH;
                Some(&mut self.frame_buf[base..base + VISIBLE_WIDTH])
            } else {
                None
            }
        } else {
            None
        };

        // Playfield-only fast path: when no player, missile, or ball is active on this span,
        // zero collisions can occur and object counters advance in O(1).
        if p0_eff == 0 && p1_eff == 0 && !m0_on && !m1_on && !bl_on {
            let last_x = x_end - 1;
            if let Some(row) = row {
                let bk = colors[0];
                let pf_left = if !pfp && score { colors[2] } else { colors[1] };
                let pf_right = if !pfp && score { colors[3] } else { colors[1] };
                for (x, dst) in (x0..x_end).zip(&mut row[x0..x_end]) {
                    if (x & 3) == 0 {
                        pf_latched = ((pf_line >> (x >> 2)) & 1) as u8;
                    }
                    *dst =
                        if pf_latched != 0 { if x < 80 { pf_left } else { pf_right } } else { bk };
                }
            } else if (last_x & !3) >= x0 {
                // Only need the final latched playfield bit at the last 4-clock boundary.
                pf_latched = ((pf_line >> (last_x >> 2)) & 1) as u8;
            }
            self.advance_objects(span as u8);
            self.pf_latched = pf_latched;
            self.hpos += span;
            self.clocks += u64::from(span);
            if self.hpos == CLOCKS_PER_LINE {
                self.finish_scanline();
            }
            return;
        }

        if let Some(row) = row {
            for (x, dst) in (x0..x_end).zip(&mut row[x0..x_end]) {
                if (x & 3) == 0 {
                    pf_latched = ((pf_line >> (x >> 2)) & 1) as u8;
                }
                let mut mask = 0usize;
                if p0_eff != 0 && (p0_eff & p0_table[usize::from(p0)]) != 0 {
                    mask |= BIT_P0;
                }
                if p1_eff != 0 && (p1_eff & p1_table[usize::from(p1)]) != 0 {
                    mask |= BIT_P1;
                }
                if m0_on && m0_table[usize::from(m0)] != 0 {
                    mask |= BIT_M0;
                }
                if m1_on && m1_table[usize::from(m1)] != 0 {
                    mask |= BIT_M1;
                }
                if pf_latched != 0 {
                    mask |= BIT_PF;
                }
                if bl_on && bl < bl_w {
                    mask |= BIT_BL;
                }
                coll |= COLLISION_LUT[mask];
                let prio_mode = if pfp {
                    1
                } else if score {
                    if x < 80 { 2 } else { 3 }
                } else {
                    0
                };
                *dst = colors[usize::from(COLOR_SLOT[prio_mode][mask])];
                p0 = inc160(p0);
                p1 = inc160(p1);
                m0 = inc160(m0);
                m1 = inc160(m1);
                bl = inc160(bl);
            }
        } else {
            for x in x0..x_end {
                if (x & 3) == 0 {
                    pf_latched = ((pf_line >> (x >> 2)) & 1) as u8;
                }
                let mut mask = 0usize;
                if p0_eff != 0 && (p0_eff & p0_table[usize::from(p0)]) != 0 {
                    mask |= BIT_P0;
                }
                if p1_eff != 0 && (p1_eff & p1_table[usize::from(p1)]) != 0 {
                    mask |= BIT_P1;
                }
                if m0_on && m0_table[usize::from(m0)] != 0 {
                    mask |= BIT_M0;
                }
                if m1_on && m1_table[usize::from(m1)] != 0 {
                    mask |= BIT_M1;
                }
                if pf_latched != 0 {
                    mask |= BIT_PF;
                }
                if bl_on && bl < bl_w {
                    mask |= BIT_BL;
                }
                coll |= COLLISION_LUT[mask];
                p0 = inc160(p0);
                p1 = inc160(p1);
                m0 = inc160(m0);
                m1 = inc160(m1);
                bl = inc160(bl);
            }
        }

        self.p0_pos = p0;
        self.p1_pos = p1;
        self.m0_pos = if self.resmp0 { self.locked_missile_pos(p0, self.nusiz0) } else { m0 };
        self.m1_pos = if self.resmp1 { self.locked_missile_pos(p1, self.nusiz1) } else { m1 };
        self.bl_pos = bl;
        self.pf_latched = pf_latched;
        self.collisions = coll;
        self.hpos += span;
        self.clocks += u64::from(span);
        if self.hpos == CLOCKS_PER_LINE {
            self.finish_scanline();
        }
    }

    /// Advances exactly one color clock, handling HMOVE extra clocks, visible rendering,
    /// collisions, and end-of-scanline wrap.
    #[inline]
    fn step_one_clock(&mut self) {
        let vis_start = if self.hmove_blank { HBLANK_CLOCKS + 8 } else { HBLANK_CLOCKS };
        let in_visible = self.hpos >= vis_start;

        // HMOVE extra clocking: ticks every 4 clocks while `hmove_counter` runs (1..=60 -> 15 steps).
        // Per Towers' TIA Hardware Notes, objects receive an extra clock during HBLANK when their
        // latch is still set, and each latch clears when the 4-bit counter matches `hm ^ 8`.
        if self.hmove_counter > 0 {
            let phase = self.hmove_counter - 1;
            if (phase & 3) == 0 {
                let cmp = phase >> 2; // 0..15
                for i in 0..5usize {
                    if (self.hm[i] ^ 0x08) == cmp {
                        self.hmove_latches &= !(1 << i);
                    }
                }
                if !in_visible && self.hmove_latches != 0 {
                    if (self.hmove_latches & 0x01) != 0 {
                        self.p0_pos = inc160(self.p0_pos);
                    }
                    if (self.hmove_latches & 0x02) != 0 {
                        self.p1_pos = inc160(self.p1_pos);
                    }
                    if (self.hmove_latches & 0x04) != 0 {
                        self.m0_pos = inc160(self.m0_pos);
                    }
                    if (self.hmove_latches & 0x08) != 0 {
                        self.m1_pos = inc160(self.m1_pos);
                    }
                    if (self.hmove_latches & 0x10) != 0 {
                        self.bl_pos = inc160(self.bl_pos);
                    }
                }
            }
            self.hmove_counter += 1;
            if self.hmove_counter > 64 {
                self.hmove_counter = 0;
                self.hmove_latches = 0;
            }
        }

        if self.hpos >= HBLANK_CLOCKS {
            let x = (self.hpos - HBLANK_CLOCKS) as usize;
            // Latch playfield bit on 4-clock boundaries (`x & 3 == 0`).
            if (x & 3) == 0 {
                self.pf_latched = ((self.pf_line >> (x >> 2)) & 1) as u8;
            }

            if !in_visible {
                // Extended HMOVE blanking (`68..76`): black pixel, object counters frozen.
                if !self.headless {
                    self.put_pixel(x, 0);
                }
            } else if (self.vblank & 0x02) != 0 {
                // VBLANK active: black pixel, no collisions, object counters still advance.
                if !self.headless {
                    self.put_pixel(x, 0);
                }
                self.advance_objects_one();
            } else {
                // Active visible pixel: evaluate all 6 objects via L1 LUTs.
                let mut mask = 0usize;
                if (self.p0_eff
                    & PLAYER_MASK[usize::from(self.nusiz0 & 7)][usize::from(self.p0_pos)])
                    != 0
                {
                    mask |= BIT_P0;
                }
                if (self.p1_eff
                    & PLAYER_MASK[usize::from(self.nusiz1 & 7)][usize::from(self.p1_pos)])
                    != 0
                {
                    mask |= BIT_P1;
                }
                if self.enam0
                    && !self.resmp0
                    && MISSILE_MASK[missile_cfg(self.nusiz0)][usize::from(self.m0_pos)] != 0
                {
                    mask |= BIT_M0;
                }
                if self.enam1
                    && !self.resmp1
                    && MISSILE_MASK[missile_cfg(self.nusiz1)][usize::from(self.m1_pos)] != 0
                {
                    mask |= BIT_M1;
                }
                if self.pf_latched != 0 {
                    mask |= BIT_PF;
                }
                if self.ball_enabled() && self.bl_pos < self.ball_width() {
                    mask |= BIT_BL;
                }

                self.collisions |= COLLISION_LUT[mask];

                if !self.headless {
                    let prio_mode = if (self.ctrlpf & 0x04) != 0 {
                        1
                    } else if (self.ctrlpf & 0x02) != 0 {
                        if x < 80 { 2 } else { 3 }
                    } else {
                        0
                    };
                    let color = self.colors[usize::from(COLOR_SLOT[prio_mode][mask])];
                    self.put_pixel(x, color);
                }

                self.advance_objects_one();
            }
        }

        self.hpos += 1;
        self.clocks += 1;
        if self.hpos == CLOCKS_PER_LINE {
            self.finish_scanline();
        }
    }

    /// Handles end-of-scanline bookkeeping (`hpos == 228 -> 0`).
    #[inline]
    fn finish_scanline(&mut self) {
        self.hpos = 0;
        self.wsync = false;
        self.hmove_blank = false;

        // Paddle capacitor charging counts scanlines while `VBLANK.7` (dump) is 0.
        if (self.vblank & 0x80) == 0 && self.paddle_lines < 512 {
            self.paddle_lines += 1;
        }

        if self.vsync {
            self.vsync_lines = self.vsync_lines.saturating_add(1);
        } else {
            self.scanline = self.scanline.saturating_add(1);
            if self.scanline >= self.standard.max_lines() {
                self.scanline = 0;
                self.frame_ready = true;
            }
        }
    }

    /// Ticks both audio channels once and pushes the mixed mono sample.
    #[inline]
    fn tick_audio(&mut self) {
        let s0 = self.channels[0].tick();
        let s1 = self.channels[1].tick();
        if self.audio_buf.len() < MAX_AUDIO_SAMPLES {
            self.audio_buf.push(mix_sample(s0, s1));
        }
    }

    #[inline(always)]
    fn advance_objects_one(&mut self) {
        self.p0_pos = inc160(self.p0_pos);
        self.p1_pos = inc160(self.p1_pos);
        self.m0_pos = inc160(self.m0_pos);
        self.m1_pos = inc160(self.m1_pos);
        self.bl_pos = inc160(self.bl_pos);
        if self.resmp0 {
            self.m0_pos = self.locked_missile_pos(self.p0_pos, self.nusiz0);
        }
        if self.resmp1 {
            self.m1_pos = self.locked_missile_pos(self.p1_pos, self.nusiz1);
        }
    }

    #[inline(always)]
    fn advance_objects(&mut self, delta: u8) {
        self.p0_pos = add160(self.p0_pos, delta);
        self.p1_pos = add160(self.p1_pos, delta);
        self.m0_pos = add160(self.m0_pos, delta);
        self.m1_pos = add160(self.m1_pos, delta);
        self.bl_pos = add160(self.bl_pos, delta);
        if self.resmp0 {
            self.m0_pos = self.locked_missile_pos(self.p0_pos, self.nusiz0);
        }
        if self.resmp1 {
            self.m1_pos = self.locked_missile_pos(self.p1_pos, self.nusiz1);
        }
    }

    /// Missile horizontal phase when locked to its player (`RESMP0`/`RESMP1`): centered inside
    /// the player (offset +3 for 1x, +6 for 2x, +10 for 4x; Towers' TIA Hardware Notes).
    #[inline(always)]
    fn locked_missile_pos(&self, player_pos: u8, nusiz: u8) -> u8 {
        let offset = match nusiz & 7 {
            5 => 6u8,
            7 => 10u8,
            _ => 3u8,
        };
        if player_pos >= offset { player_pos - offset } else { player_pos + (160 - offset) }
    }

    #[inline(always)]
    fn ball_enabled(&self) -> bool {
        if self.vdelbl { self.enabl_old } else { self.enabl }
    }

    #[inline(always)]
    fn ball_width(&self) -> u8 {
        1u8 << ((self.ctrlpf >> 4) & 3)
    }

    #[inline(always)]
    fn put_pixel(&mut self, x: usize, color: u8) {
        let start = self.standard.start_line();
        if self.scanline >= start {
            let y = usize::from(self.scanline - start);
            if y < self.standard.height() {
                self.frame_buf[y * VISIBLE_WIDTH + x] = color;
            }
        }
    }

    #[inline]
    fn fill_span(&mut self, x_start: u16, len: u16, color: u8) {
        let start = self.standard.start_line();
        if self.scanline >= start {
            let y = usize::from(self.scanline - start);
            if y < self.standard.height() {
                let base = y * VISIBLE_WIDTH + usize::from(x_start);
                self.frame_buf[base..base + usize::from(len)].fill(color);
            }
        }
    }

    /// Reads a TIA register (`address & 0x0F`). Bits 5..0 are undriven on the TIA and retain
    /// `data_bus` (floating bus).
    #[inline]
    #[must_use]
    pub fn read(&self, address: u16, data_bus: u8) -> u8 {
        let reg = address & 0x0F;
        let low = data_bus & 0x3F;
        match reg {
            0x00..=0x07 => {
                let shift = reg * 2;
                let bits = ((self.collisions >> shift) & 0x03) as u8;
                (bits << 6) | low
            }
            0x08..=0x0B => {
                // Paddle capacitor ports INPT0..INPT3 (bit 7 = 1 when charged, 0 while dumped).
                let idx = usize::from(reg - 0x08);
                let high = if (self.vblank & 0x80) != 0 {
                    false
                } else {
                    match self.inputs.paddles[idx] {
                        Some(threshold) => self.paddle_lines >= threshold,
                        None => true,
                    }
                };
                (u8::from(high) << 7) | (data_bus & 0x7F)
            }
            0x0C => {
                // INPT4: Player 0 fire button (active low).
                let high = if (self.vblank & 0x40) != 0 {
                    self.inpt4_latch && !self.inputs.fire0
                } else {
                    !self.inputs.fire0
                };
                (u8::from(high) << 7) | (data_bus & 0x7F)
            }
            0x0D => {
                // INPT5: Player 1 fire button (active low).
                let high = if (self.vblank & 0x40) != 0 {
                    self.inpt5_latch && !self.inputs.fire1
                } else {
                    !self.inputs.fire1
                };
                (u8::from(high) << 7) | (data_bus & 0x7F)
            }
            _ => data_bus & 0x3F,
        }
    }

    /// Writes a TIA register (`address & 0x3F`).
    #[inline]
    pub fn write(&mut self, address: u16, value: u8) {
        match address & 0x3F {
            // VSYNC
            0x00 => {
                let active = (value & 0x02) != 0;
                if self.vsync && !active && self.vsync_lines >= 1 {
                    // Falling edge after active VSYNC begins a new frame.
                    self.scanline = 0;
                    self.vsync_lines = 0;
                    self.frame_ready = true;
                }
                if active && !self.vsync {
                    self.vsync_lines = 0;
                }
                self.vsync = active;
            }
            // VBLANK
            0x01 => {
                let old_latch = (self.vblank & 0x40) != 0;
                let new_latch = (value & 0x40) != 0;
                if !new_latch || !old_latch {
                    self.inpt4_latch = !self.inputs.fire0;
                    self.inpt5_latch = !self.inputs.fire1;
                }
                if (value & 0x80) != 0 {
                    self.paddle_lines = 0;
                }
                self.vblank = value;
            }
            // WSYNC
            0x02 => {
                self.wsync = true;
            }
            // RSYNC: resets horizontal sync counter to 0.
            0x03 => {
                self.hpos = 0;
            }
            // NUSIZ0 / NUSIZ1
            0x04 => self.nusiz0 = value & 0x37,
            0x05 => self.nusiz1 = value & 0x37,
            // COLUP0, COLUP1, COLUPF, COLUBK (7-bit index in bits 7..1)
            0x06 => self.colors[2] = value >> 1,
            0x07 => self.colors[3] = value >> 1,
            0x08 => self.colors[1] = value >> 1,
            0x09 => self.colors[0] = value >> 1,
            // CTRLPF
            0x0A => {
                self.ctrlpf = value;
                self.schedule_pf_update();
            }
            // REFP0 / REFP1
            0x0B => {
                self.refp0 = (value & 0x08) != 0;
                self.update_p0_eff();
            }
            0x0C => {
                self.refp1 = (value & 0x08) != 0;
                self.update_p1_eff();
            }
            // PF0, PF1, PF2
            0x0D => {
                self.pf0 = value & 0xF0;
                self.schedule_pf_update();
            }
            0x0E => {
                self.pf1 = value;
                self.schedule_pf_update();
            }
            0x0F => {
                self.pf2 = value;
                self.schedule_pf_update();
            }
            // RESP0 / RESP1: player reset strobe.
            // During HBLANK, appears at visible X = 3 (phase `160 - 3 = 157` when active starts).
            // During active display, appears 5 clocks after strobe (phase `160 - 5 = 155`).
            0x10 => self.p0_pos = reset_player_phase(self.hpos),
            0x11 => self.p1_pos = reset_player_phase(self.hpos),
            // RESM0 / RESM1 / RESBL: missile/ball reset strobe.
            // During HBLANK, visible X = 2 (`158`). During active display, 4 clocks later (`156`).
            0x12 => self.m0_pos = reset_missile_phase(self.hpos),
            0x13 => self.m1_pos = reset_missile_phase(self.hpos),
            0x14 => self.bl_pos = reset_missile_phase(self.hpos),
            // Audio registers
            0x15 => self.channels[0].write_audc(value),
            0x16 => self.channels[1].write_audc(value),
            0x17 => self.channels[0].write_audf(value),
            0x18 => self.channels[1].write_audf(value),
            0x19 => self.channels[0].write_audv(value),
            0x1A => self.channels[1].write_audv(value),
            // GRP0: also latches GRP1 -> GRP1_OLD (Stella Programmer's Guide).
            0x1B => {
                self.grp0 = value;
                self.grp1_old = self.grp1;
                self.update_p0_eff();
                self.update_p1_eff();
            }
            // GRP1: also latches GRP0 -> GRP0_OLD and ENABL -> ENABL_OLD.
            0x1C => {
                self.grp1 = value;
                self.grp0_old = self.grp0;
                self.enabl_old = self.enabl;
                self.update_p0_eff();
                self.update_p1_eff();
            }
            // ENAM0, ENAM1, ENABL
            0x1D => self.enam0 = (value & 0x02) != 0,
            0x1E => self.enam1 = (value & 0x02) != 0,
            0x1F => self.enabl = (value & 0x02) != 0,
            // HMP0, HMP1, HMM0, HMM1, HMBL (top 4 bits)
            0x20 => self.hm[0] = value >> 4,
            0x21 => self.hm[1] = value >> 4,
            0x22 => self.hm[2] = value >> 4,
            0x23 => self.hm[3] = value >> 4,
            0x24 => self.hm[4] = value >> 4,
            // VDELP0, VDELP1, VDELBL
            0x25 => {
                self.vdelp0 = (value & 0x01) != 0;
                self.update_p0_eff();
            }
            0x26 => {
                self.vdelp1 = (value & 0x01) != 0;
                self.update_p1_eff();
            }
            0x27 => self.vdelbl = (value & 0x01) != 0,
            // RESMP0, RESMP1
            0x28 => {
                self.resmp0 = (value & 0x02) != 0;
                if self.resmp0 {
                    self.m0_pos = self.locked_missile_pos(self.p0_pos, self.nusiz0);
                }
            }
            0x29 => {
                self.resmp1 = (value & 0x02) != 0;
                if self.resmp1 {
                    self.m1_pos = self.locked_missile_pos(self.p1_pos, self.nusiz1);
                }
            }
            // HMOVE: strobe horizontal motion.
            // Starts extra-clock phase (0..15 clocks at 1/4 rate) and extends HBLANK by 8 clocks
            // when strobed during HBLANK (`hpos < 76`).
            0x2A => {
                if self.hpos < HBLANK_CLOCKS + 8 {
                    self.hmove_blank = true;
                }
                self.hmove_latches = 0x1F;
                self.hmove_counter = 1;
            }
            // HMCLR: clears all five motion registers to 0.
            0x2B => self.hm = [0; 5],
            // CXCLR: clears all collision latches.
            0x2C => self.collisions = 0,
            _ => {}
        }
    }

    #[inline]
    fn update_p0_eff(&mut self) {
        let g = if self.vdelp0 { self.grp0_old } else { self.grp0 };
        self.p0_eff = if self.refp0 { g } else { g.reverse_bits() };
    }

    #[inline]
    fn update_p1_eff(&mut self) {
        let g = if self.vdelp1 { self.grp1_old } else { self.grp1 };
        self.p1_eff = if self.refp1 { g } else { g.reverse_bits() };
    }

    /// Rebuilds the 40-bit playfield line and schedules it with the real TIA's 2-color-clock
    /// propagation delay so cycle-48 asymmetric playfield writes take effect cleanly at X = 80.
    #[inline]
    fn schedule_pf_update(&mut self) {
        let mut left = 0u64;
        // PF0 bits 4..7 -> blocks 0..4
        left |= u64::from(self.pf0 >> 4);
        // PF1 bits 7..0 (MSB first) -> blocks 4..12
        left |= u64::from(self.pf1.reverse_bits()) << 4;
        // PF2 bits 0..7 (LSB first) -> blocks 12..20
        left |= u64::from(self.pf2) << 12;

        let right = if (self.ctrlpf & 0x01) != 0 {
            // Reflected: reverse the 20 bits of `left`.
            (left.reverse_bits()) >> 44
        } else {
            left
        };
        self.pf_pending_line = left | (right << 20);
        self.pf_delay = 2;
    }
}

#[inline(always)]
fn inc160(v: u8) -> u8 {
    let next = v + 1;
    if next >= 160 { 0 } else { next }
}

#[inline(always)]
fn add160(v: u8, delta: u8) -> u8 {
    let sum = u16::from(v) + u16::from(delta);
    (sum % 160) as u8
}

#[inline(always)]
fn missile_cfg(nusiz: u8) -> usize {
    usize::from(((nusiz & 0x30) >> 1) | (nusiz & 0x07))
}

#[inline(always)]
fn reset_player_phase(hpos: u16) -> u8 {
    if hpos < HBLANK_CLOCKS { 157 } else { 155 }
}

#[inline(always)]
fn reset_missile_phase(hpos: u16) -> u8 {
    if hpos < HBLANK_CLOCKS { 158 } else { 156 }
}
