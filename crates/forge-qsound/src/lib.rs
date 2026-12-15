//! Clean-room Capcom QSound DL-1425 DSP high-level synthesizer (HLE).
//!
//! Implements the public Capcom QSound DL-1425 DSP command protocol and synthesis pipeline without
//! requiring an external `dl-1425.bin` DSP program ROM:
//! - 16 looping 8-bit signed PCM voices with 12-bit fractional phase accumulators and 15-bit bank
//!   addressing (`2 GiB` virtual ROM window, wrapped modulo ROM length);
//! - 3 interleaved 8 kHz 4-bit ADPCM channels (one nibble per channel every 6 native samples);
//! - 1024-sample mono echo delay line with 2-sample smoothing filter and signed feedback;
//! - 33-step analytical constant-power stereo panning curve (`round(sin(i * pi / 64) * 16384)`);
//! - Z80 host command interface (`0xD000` data high, `0xD001` data low, `0xD002` register select,
//!   `0xD007` ready status `0x80` / `0x00`);
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`QSND` v1).

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// QSound DSP master clock frequency in Hz (`60 MHz`).
pub const QSOUND_MASTER_CLOCK_HZ: u64 = 60_000_000;

/// Master clocks per native stereo QSound output sample (`2 * 1248 = 2496` -> `24,038.46 Hz`).
pub const QSOUND_CLOCKS_PER_SAMPLE: u64 = 2 * 1248;

/// Native QSound output sample rate in Hz (`60,000,000 / 2496` = `24,038.4615... Hz`).
pub const QSOUND_SAMPLE_RATE: f64 = QSOUND_MASTER_CLOCK_HZ as f64 / QSOUND_CLOCKS_PER_SAMPLE as f64;

/// Number of looping PCM playback voices.
pub const NUM_PCM_VOICES: usize = 16;

/// Number of interleaved 8 kHz ADPCM voices.
pub const NUM_ADPCM_VOICES: usize = 3;

/// Echo ring-buffer capacity in native samples.
pub const ECHO_BUFFER_LEN: usize = 1024;

/// Base value of the QSound stereo pan register (`0x110` = hard left, `0x120` = center, `0x130` = hard right).
pub const PAN_TABLE_BASE: u16 = 0x110;

const DELAY_BASE_OFFSET: i16 = 0x554;
const DELAY_BASE_OFFSET2: i16 = 0x53C;

const STATE_BOOT: u16 = 0x000;
const STATE_INIT2: u16 = 0x61A;
const STATE_REFRESH1: u16 = 0x039;
const STATE_REFRESH2: u16 = 0x04F;
const STATE_NORMAL1: u16 = 0x314;
const STATE_NORMAL2: u16 = 0x6B2;

/// Clean-room analytical constant-power pan curve (`0..=32` -> Q14 gain `0..=16384`).
///
/// Computed from `round(sin(i * pi / 64) * 16384)`: `PAN_CURVE[0] = 0`,
/// `PAN_CURVE[16] = 11585` (`-3 dB` center), `PAN_CURVE[32] = 16384` (`0 dB`).
pub const PAN_CURVE: [i32; 33] = [
    0, 804, 1606, 2404, 3196, 3981, 4756, 5520, 6270, 7005, 7723, 8423, 9102, 9760, 10394, 11003,
    11585, 12140, 12665, 13160, 13623, 14053, 14449, 14811, 15137, 15426, 15679, 15893, 16069,
    16207, 16305, 16364, 16384,
];

/// Clean-room 4-bit ADPCM step-size scale factors (Q6 fixed-point, `64` = `1.0x`),
/// indexed by `step + 8` for signed 4-bit `step` (`-8..=+7`): symmetric around `0` (`-3..=+3` -> 58).
const ADPCM_STEP_MUL: [i32; 16] =
    [154, 154, 128, 102, 77, 58, 58, 58, 58, 58, 58, 58, 77, 102, 128, 154];

/// One of the 16 QSound PCM playback voices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QSoundVoice {
    bank: u16,
    addr: i16,
    phase: u16,
    rate: u16,
    loop_len: i16,
    end_addr: i16,
    volume: i16,
    echo: i16,
}

impl QSoundVoice {
    fn update(&mut self, rom: &[u8], echo_out: &mut i32) -> i16 {
        let sample = read_sample(rom, self.bank, self.addr as u16);
        let output = ((i32::from(self.volume) * i32::from(sample)) >> 14) as i16;

        *echo_out = echo_out.wrapping_add((i32::from(output) * i32::from(self.echo)) << 2);

        let cur_phase = (i32::from(self.addr) << 12) | i32::from(self.phase >> 4);
        let mut new_phase = i32::from(self.rate).wrapping_add(cur_phase);
        if (new_phase >> 12) >= i32::from(self.end_addr) {
            new_phase = new_phase.wrapping_sub(i32::from(self.loop_len) << 12);
        }
        new_phase = new_phase.clamp(-0x0800_0000, 0x07FF_FFFF);
        self.addr = (new_phase >> 12) as i16;
        self.phase = ((new_phase << 4) & 0xFFFF) as u16;
        output
    }
}

impl Stateful for QSoundVoice {
    fn state(&mut self, io: &mut StateIo) {
        self.bank.state(io);
        self.addr.state(io);
        self.phase.state(io);
        self.rate.state(io);
        self.loop_len.state(io);
        self.end_addr.state(io);
        self.volume.state(io);
        self.echo.state(io);
    }
}

/// One of the 3 QSound 8 kHz ADPCM playback voices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QSoundAdpcm {
    start_addr: u16,
    end_addr: u16,
    bank: u16,
    volume: i16,
    flag: u16,
    cur_vol: i16,
    step_size: i16,
    cur_addr: u16,
}

impl QSoundAdpcm {
    fn update(&mut self, rom: &[u8], mut curr_sample: i16, nibble: u8) -> i16 {
        let raw_step: i8 = if nibble == 0 {
            if self.cur_addr == self.end_addr {
                self.cur_vol = 0;
            }
            if self.flag != 0 {
                curr_sample = 0;
                self.flag = 0;
                self.step_size = 10;
                self.cur_vol = self.volume;
                self.cur_addr = self.start_addr;
            }
            (read_sample(rom, self.bank, self.cur_addr) >> 8) as i8
        } else {
            let addr = self.cur_addr;
            self.cur_addr = self.cur_addr.wrapping_add(1);
            (read_sample(rom, self.bank, addr) >> 4) as i8
        };

        let step = raw_step >> 4;
        let mut delta = ((1 + (i32::from(step) << 1).abs()) * i32::from(self.step_size)) >> 1;
        if step <= 0 {
            delta = -delta;
        }
        delta = (delta + i32::from(curr_sample)).clamp(-32_768, 32_767);

        let idx = ((i32::from(step) + 8).clamp(0, 15)) as usize;
        let next_step = (ADPCM_STEP_MUL[idx] * i32::from(self.step_size)) >> 6;
        self.step_size = next_step.clamp(1, 2000) as i16;

        ((delta * i32::from(self.cur_vol)) >> 16) as i16
    }
}

impl Stateful for QSoundAdpcm {
    fn state(&mut self, io: &mut StateIo) {
        self.start_addr.state(io);
        self.end_addr.state(io);
        self.bank.state(io);
        self.volume.state(io);
        self.flag.state(io);
        self.cur_vol.state(io);
        self.step_size.state(io);
        self.cur_addr.state(io);
    }
}

/// Mono echo delay line with 2-sample moving-average smoothing and feedback.
#[derive(Clone, Debug, PartialEq, Eq)]
struct QSoundEcho {
    end_pos: u16,
    feedback: i16,
    length: i16,
    last_sample: i16,
    delay_line: [i16; ECHO_BUFFER_LEN],
    delay_pos: u16,
}

impl Default for QSoundEcho {
    fn default() -> Self {
        Self {
            end_pos: 0,
            feedback: 0,
            length: 0,
            last_sample: 0,
            delay_line: [0; ECHO_BUFFER_LEN],
            delay_pos: 0,
        }
    }
}

impl QSoundEcho {
    fn apply(&mut self, input: i32) -> i16 {
        let pos = usize::from(self.delay_pos & 0x3FF);
        let raw_old = i32::from(self.delay_line[pos]);
        let prev = i32::from(self.last_sample);
        self.last_sample = raw_old as i16;
        let old_sample = (raw_old + prev) >> 1;

        let new_sample = input.wrapping_add((old_sample * i32::from(self.feedback)) << 2);
        self.delay_line[pos] = (new_sample >> 16) as i16;

        self.delay_pos = self.delay_pos.wrapping_add(1);
        if i32::from(self.delay_pos) >= i32::from(self.length) {
            self.delay_pos = 0;
        }
        old_sample as i16
    }
}

impl Stateful for QSoundEcho {
    fn state(&mut self, io: &mut StateIo) {
        self.end_pos.state(io);
        self.feedback.state(io);
        self.length.state(io);
        self.last_sample.state(io);
        self.delay_line.state(io);
        self.delay_pos.state(io);
    }
}

/// Clean-room Capcom QSound DL-1425 HLE synthesizer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QSoundHle {
    data_latch: u16,
    out: [i16; 2],
    voices: [QSoundVoice; NUM_PCM_VOICES],
    adpcm: [QSoundAdpcm; NUM_ADPCM_VOICES],
    voice_pan: [u16; NUM_PCM_VOICES + NUM_ADPCM_VOICES],
    voice_output: [i16; NUM_PCM_VOICES + NUM_ADPCM_VOICES],
    echo: QSoundEcho,
    wet_delay: [i16; 2],
    dry_delay: [i16; 2],
    wet_vol: [i16; 2],
    dry_vol: [i16; 2],
    filter_pos: [u16; 2],
    alt_filter_pos: [u16; 2],
    delay_update: u16,
    state_id: u16,
    next_state: u16,
    state_counter: u8,
    ready_flag: u8,
}

/// Convenient alias for [`QSoundHle`].
pub type QSound = QSoundHle;

impl Default for QSoundHle {
    fn default() -> Self {
        Self::new()
    }
}

impl QSoundHle {
    /// Creates a freshly reset QSound HLE synthesizer.
    #[must_use]
    pub fn new() -> Self {
        let mut s = Self {
            data_latch: 0,
            out: [0; 2],
            voices: [QSoundVoice::default(); NUM_PCM_VOICES],
            adpcm: [QSoundAdpcm::default(); NUM_ADPCM_VOICES],
            voice_pan: [PAN_TABLE_BASE + 0x10; NUM_PCM_VOICES + NUM_ADPCM_VOICES],
            voice_output: [0; NUM_PCM_VOICES + NUM_ADPCM_VOICES],
            echo: QSoundEcho::default(),
            wet_delay: [0; 2],
            dry_delay: [0; 2],
            wet_vol: [0x3FFF; 2],
            dry_vol: [0x3FFF; 2],
            filter_pos: [0; 2],
            alt_filter_pos: [0; 2],
            delay_update: 0,
            state_id: STATE_BOOT,
            next_state: STATE_REFRESH1,
            state_counter: 0,
            ready_flag: 0,
        };
        s.reset();
        s
    }

    /// Resets the QSound DSP to power-on boot state.
    pub fn reset(&mut self) {
        self.data_latch = 0;
        self.out = [0; 2];
        self.voices = [QSoundVoice::default(); NUM_PCM_VOICES];
        for v in &mut self.voices {
            v.bank = 0x8000;
        }
        self.adpcm = [QSoundAdpcm::default(); NUM_ADPCM_VOICES];
        for a in &mut self.adpcm {
            a.bank = 0x8000;
        }
        self.voice_pan = [PAN_TABLE_BASE + 0x10; NUM_PCM_VOICES + NUM_ADPCM_VOICES];
        self.voice_output = [0; NUM_PCM_VOICES + NUM_ADPCM_VOICES];
        self.echo = QSoundEcho::default();
        self.echo.end_pos = (DELAY_BASE_OFFSET + 6) as u16;
        self.wet_delay = [0; 2];
        self.dry_delay = [46, 48];
        self.wet_vol = [0x3FFF; 2];
        self.dry_vol = [0x3FFF; 2];
        self.filter_pos = [0; 2];
        self.alt_filter_pos = [0; 2];
        self.delay_update = 1;
        self.state_id = STATE_BOOT;
        self.next_state = STATE_REFRESH1;
        self.state_counter = 0;
        self.ready_flag = 0;
    }

    /// Host Z80 write to the QSound command interface:
    /// - `offset = 0` (`0xD000`): latch high byte of 16-bit data word;
    /// - `offset = 1` (`0xD001`): latch low byte of 16-bit data word;
    /// - `offset = 2` (`0xD002`): commit latched 16-bit word to DSP register `data`.
    pub fn write(&mut self, offset: u8, data: u8) {
        match offset {
            0 => self.data_latch = (self.data_latch & 0x00FF) | (u16::from(data) << 8),
            1 => self.data_latch = (self.data_latch & 0xFF00) | u16::from(data),
            2 => self.write_reg(data, self.data_latch),
            _ => {}
        }
    }

    /// Host Z80 read from the status port (`0xD007`): returns `0x80` when ready, `0x00` when busy.
    #[must_use]
    pub const fn read_status(&self) -> u8 {
        self.ready_flag
    }

    /// Returns `true` when the DSP command interface is ready for the next write.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        (self.ready_flag & 0x80) != 0
    }

    /// Returns the most recently synthesized `(left, right)` stereo output sample.
    #[must_use]
    pub const fn output(&self) -> (i16, i16) {
        (self.out[0], self.out[1])
    }

    /// Directly writes a 16-bit value to QSound DSP command register `addr` (`0x00..=0xFF`).
    pub fn write_reg(&mut self, addr: u8, data: u16) {
        match addr {
            0x00..=0x7F => {
                let i = usize::from(addr >> 3);
                match addr & 7 {
                    0 => self.voices[(i + 1) % NUM_PCM_VOICES].bank = data,
                    1 => self.voices[i].addr = data as i16,
                    2 => self.voices[i].rate = data,
                    3 => self.voices[i].phase = data,
                    4 => self.voices[i].loop_len = data as i16,
                    5 => self.voices[i].end_addr = data as i16,
                    6 => self.voices[i].volume = data as i16,
                    _ => {}
                }
            }
            0x80..=0x8F => self.voice_pan[usize::from(addr - 0x80)] = data,
            0x90..=0x92 => self.voice_pan[NUM_PCM_VOICES + usize::from(addr - 0x90)] = data,
            0x93 => self.echo.feedback = data as i16,
            0xBA..=0xC9 => self.voices[usize::from(addr - 0xBA)].echo = data as i16,
            0xCA..=0xD5 => {
                let off = usize::from(addr - 0xCA);
                let i = off >> 2;
                match off & 3 {
                    0 => self.adpcm[i].start_addr = data,
                    1 => self.adpcm[i].end_addr = data,
                    2 => self.adpcm[i].bank = data,
                    3 => self.adpcm[i].volume = data as i16,
                    _ => {}
                }
            }
            0xD6..=0xD8 => self.adpcm[usize::from(addr - 0xD6)].flag = data,
            0xD9 => self.echo.end_pos = data,
            0xDA => self.filter_pos[0] = data,
            0xDB => self.alt_filter_pos[0] = data,
            0xDC => self.filter_pos[1] = data,
            0xDD => self.alt_filter_pos[1] = data,
            0xDE => self.wet_delay[0] = data as i16,
            0xDF => self.dry_delay[0] = data as i16,
            0xE0 => self.wet_delay[1] = data as i16,
            0xE1 => self.dry_delay[1] = data as i16,
            0xE2 => self.delay_update = data,
            0xE3 => self.next_state = data,
            0xE4 => self.wet_vol[0] = data as i16,
            0xE5 => self.dry_vol[0] = data as i16,
            0xE6 => self.wet_vol[1] = data as i16,
            0xE7 => self.dry_vol[1] = data as i16,
            _ => {}
        }
        self.ready_flag = 0;
    }

    /// Advances the QSound DSP by one native stereo sample (`24,038.46 Hz`) and returns
    /// `(left, right)`.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        match self.state_id {
            STATE_REFRESH1 => {
                self.state_id = STATE_NORMAL1;
                self.next_state = STATE_NORMAL1;
            }
            STATE_REFRESH2 => {
                self.state_id = STATE_NORMAL2;
                self.next_state = STATE_NORMAL2;
            }
            STATE_NORMAL1 | STATE_NORMAL2 => {
                self.step_normal(rom);
            }
            _ => {
                self.step_init();
            }
        }
        (self.out[0], self.out[1])
    }

    /// Fills `dst` with native-rate stereo `(left, right)` samples without allocating.
    pub fn render_stereo(&mut self, rom: &[u8], dst: &mut [(i16, i16)]) {
        for slot in dst.iter_mut() {
            *slot = self.step_sample(rom);
        }
    }

    fn step_init(&mut self) {
        let mode2 = self.state_id == STATE_INIT2;
        if self.state_counter >= 2 {
            self.state_counter = 0;
            self.state_id = self.next_state;
            return;
        }
        if self.state_counter == 1 {
            self.state_counter = 2;
            return;
        }

        self.voices = [QSoundVoice::default(); NUM_PCM_VOICES];
        for v in &mut self.voices {
            v.bank = 0x8000;
        }
        self.adpcm = [QSoundAdpcm::default(); NUM_ADPCM_VOICES];
        for a in &mut self.adpcm {
            a.bank = 0x8000;
        }
        self.echo = QSoundEcho::default();
        self.voice_pan = [PAN_TABLE_BASE + 0x10; NUM_PCM_VOICES + NUM_ADPCM_VOICES];
        self.voice_output = [0; NUM_PCM_VOICES + NUM_ADPCM_VOICES];

        if mode2 {
            self.echo.end_pos = (DELAY_BASE_OFFSET2 + 6) as u16;
            self.next_state = STATE_REFRESH2;
        } else {
            self.echo.end_pos = (DELAY_BASE_OFFSET + 6) as u16;
            self.next_state = STATE_REFRESH1;
        }
        self.wet_vol = [0x3FFF; 2];
        self.dry_vol = [0x3FFF; 2];
        self.delay_update = 1;
        self.ready_flag = 0;
        self.state_counter = 1;
    }

    fn step_normal(&mut self, rom: &[u8]) {
        self.ready_flag = 0x80;

        let base =
            if self.state_id == STATE_NORMAL2 { DELAY_BASE_OFFSET2 } else { DELAY_BASE_OFFSET };
        let len = (self.echo.end_pos as i16).wrapping_sub(base);
        self.echo.length = len.clamp(0, ECHO_BUFFER_LEN as i16);

        let mut echo_input = 0i32;
        for i in 0..NUM_PCM_VOICES {
            self.voice_output[i] = self.voices[i].update(rom, &mut echo_input);
        }

        let adpcm_voice = usize::from(self.state_counter % 3);
        let nibble = self.state_counter / 3;
        self.voice_output[NUM_PCM_VOICES + adpcm_voice] = self.adpcm[adpcm_voice].update(
            rom,
            self.voice_output[NUM_PCM_VOICES + adpcm_voice],
            nibble,
        );

        let echo_output = self.echo.apply(echo_input);

        let mut acc_l = i32::from(echo_output) << 14;
        let mut acc_r = i32::from(echo_output) << 14;

        for i in 0..(NUM_PCM_VOICES + NUM_ADPCM_VOICES) {
            let v = i32::from(self.voice_output[i]);
            if v == 0 {
                continue;
            }
            let pan = self.voice_pan[i];
            let step = if pan >= PAN_TABLE_BASE {
                usize::from((pan - PAN_TABLE_BASE).min(32))
            } else {
                16
            };
            let gain_l = PAN_CURVE[32 - step];
            let gain_r = PAN_CURVE[step];
            acc_l = acc_l.saturating_add(v * gain_l);
            acc_r = acc_r.saturating_add(v * gain_r);
        }

        // Apply master output scale (dry/wet unity 0x3FFF -> ~1.0x).
        let scale_l = (i32::from(self.dry_vol[0]).abs().max(i32::from(self.wet_vol[0]).abs()))
            .clamp(0, 0x7FFF);
        let scale_r = (i32::from(self.dry_vol[1]).abs().max(i32::from(self.wet_vol[1]).abs()))
            .clamp(0, 0x7FFF);
        let out_l = ((i64::from(acc_l >> 13) * i64::from(scale_l)) >> 14) as i32;
        let out_r = ((i64::from(acc_r >> 13) * i64::from(scale_r)) >> 14) as i32;
        self.out[0] = out_l.clamp(-32_767, 32_767) as i16;
        self.out[1] = out_r.clamp(-32_767, 32_767) as i16;

        self.delay_update = 0;

        self.state_counter += 1;
        if self.state_counter > 5 {
            self.state_counter = 0;
            self.state_id = self.next_state;
        }
    }
}

#[inline]
fn read_sample(rom: &[u8], bank: u16, addr: u16) -> i16 {
    if rom.is_empty() {
        return 0;
    }
    let rom_addr = ((usize::from(bank & 0x7FFF)) << 16) | usize::from(addr);
    let byte = rom[rom_addr % rom.len()];
    (u16::from(byte) << 8) as i16
}

impl Stateful for QSoundHle {
    /// Section `QSND`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"QSND", 1, |io, _| {
            self.data_latch.state(io);
            self.out.state(io);
            for v in &mut self.voices {
                v.state(io);
            }
            for a in &mut self.adpcm {
                a.state(io);
            }
            self.voice_pan.state(io);
            self.voice_output.state(io);
            self.echo.state(io);
            self.wet_delay.state(io);
            self.dry_delay.state(io);
            self.wet_vol.state(io);
            self.dry_vol.state(io);
            self.filter_pos.state(io);
            self.alt_filter_pos.state(io);
            self.delay_update.state(io);
            self.state_id.state(io);
            self.next_state.state(io);
            self.state_counter.state(io);
            self.ready_flag.state(io);
        });
    }
}
