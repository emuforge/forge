//! Making samples: runs of them for each group whose slots sound.

use crate::slot::{EXTERNAL, Phase, Slot};
use crate::tables::Tables;
use crate::{PcmVoice, Sync};

/// How the slots of an FM group feed each other, in the order they are worked out: slots 1, 3, 2
/// and 4.
#[derive(Clone, Copy)]
struct Wiring {
    /// For slots 1 to 4, the slots that modulate it (bit 0 is slot 1).
    from: [u8; 4],
    /// The slots that are heard.
    out: u8,
    /// Slot 1's feedback comes from slot 3 rather than from itself.
    feedback_from_3: bool,
}

const fn wiring(from: [u8; 4], out: u8, feedback_from_3: bool) -> Wiring {
    Wiring { from, out, feedback_from_3 }
}

const S1: u8 = 1;
const S2: u8 = 2;
const S3: u8 = 4;
const S4: u8 = 8;

/// The sixteen algorithms of four operators.
const FOUR: [Wiring; 16] = [
    wiring([0, S3, S1, S2], S4, false),
    wiring([0, S3, S1, S2], S4, true),
    wiring([0, S1 | S3, 0, S2], S4, false),
    wiring([0, S3, 0, S1 | S2], S4, false),
    wiring([0, 0, S1, S2 | S3], S4, false),
    wiring([0, 0, S1, S2 | S3], S4, true),
    wiring([0, 0, S1, S2], S3 | S4, false),
    wiring([0, 0, S1, S2], S3 | S4, true),
    wiring([0, S3, 0, S2], S1 | S4, false),
    wiring([0, 0, 0, S2 | S3], S1 | S4, false),
    wiring([0, 0, S1, 0], S2 | S3 | S4, false),
    wiring([0, 0, S1, 0], S2 | S3 | S4, true),
    wiring([0, S1, S1, S1], S2 | S3 | S4, false),
    wiring([0, S3, 0, 0], S1 | S2 | S4, false),
    wiring([0, 0, S1, S2], S1 | S3 | S4, false),
    wiring([0, 0, 0, 0], S1 | S2 | S3 | S4, false),
];

/// The four of two operators, for slots 1 and 3 (and, a place on, 2 and 4).
const TWO: [Wiring; 4] = [
    wiring([0, 0, S1, 0], S3, false),
    wiring([0, 0, S1, 0], S3, true),
    wiring([0, 0, 0, 0], S1 | S3, false),
    wiring([0, 0, S1, 0], S1 | S3, false),
];

/// The eight of three operators.
const THREE: [Wiring; 8] = [
    wiring([0, S3, S1, 0], S2, false),
    wiring([0, S3, S1, 0], S2, true),
    wiring([0, S1 | S3, 0, 0], S2, false),
    wiring([0, S3, 0, 0], S1 | S2, false),
    wiring([0, 0, S1, 0], S2 | S3, false),
    wiring([0, 0, S1, 0], S2 | S3, true),
    wiring([0, 0, 0, 0], S1 | S2 | S3, false),
    wiring([0, 0, S1, 0], S1 | S2 | S3, false),
];

/// Feedback depth for each setting: a full-scale output moves the phase by 0, 1/32, 1/16, 1/8,
/// 1/4, 1/2, 1 and 2 turns, as the data sheet has it. In 1/65536 entries for each output unit.
const FEEDBACK: [i64; 8] = [0, 16, 32, 64, 128, 256, 512, 1024];

/// Modulation depth of slots 2 to 4, which the same register sets for them: a full-scale output
/// moves the phase by 2, 1, 1/2, 1/4, 1/8, 4, 8 and 16 turns.
const MODULATION: [i64; 8] = [4096, 2048, 1024, 512, 256, 8192, 16384, 32768];

/// The gain of each slot on each output channel.
#[inline(always)]
fn channels(slot: &Slot, tables: &Tables) -> [i64; 4] {
    slot.regs.levels.map(|n| i64::from(tables.channel[usize::from(n & 15)]))
}

/// A slot's sample with its phase moved by `shift`.
#[inline(always)]
fn operator(slot: &mut Slot, shift: i64, tables: &Tables) -> i64 {
    if slot.phase == Phase::Off {
        return 0;
    }
    let at = (slot.pos as i64 + shift) >> 16 & 1023;
    let wave = tables.waves[usize::from(slot.regs.waveform & 7)][at as usize];
    slot.step_envelope();
    slot.step_lfo();
    let out = i64::from(wave) * i64::from(slot.gain(tables));
    slot.advance(tables);
    out
}

/// A run of samples of an FM group whose slots are wired as `w`.
fn fm(slots: [&mut Slot; 4], w: Wiring, tables: &Tables, out: &mut [[i32; 4]]) {
    if slots.iter().enumerate().all(|(n, s)| w.out & 1 << n == 0 || s.phase == Phase::Off) {
        // Nothing is heard; what only modulates waits with it.
        for slot in slots {
            for _ in 0..out.len() {
                slot.step_envelope();
            }
        }
        return;
    }
    let levels = [0, 1, 2, 3].map(|n: usize| channels(slots[n], tables));
    let feedback = FEEDBACK[usize::from(slots[0].regs.feedback & 7)];
    for frame in out {
        let mut made = [0; 4];
        for n in [0, 2, 1, 3] {
            let shift = if n == 0 {
                let [a, b] = slots[0].last;
                (i64::from(a) + i64::from(b)) * feedback / 2
            } else {
                let from = w.from[n];
                let sum: i64 = (0..4)
                    .filter(|&k| from & 1 << k != 0)
                    .map(|k: usize| {
                        let m = made[k] >> 16;
                        if m < -2 { m } else { m.max(0) }
                    })
                    .sum();
                sum * MODULATION[usize::from(slots[n].regs.feedback & 7)]
            };
            made[n] = operator(slots[n], shift, tables);
        }
        let back = made[if w.feedback_from_3 { 2 } else { 0 }];
        slots[0].last = [(back >> 16) as i32, slots[0].last[0]];
        for n in 0..4 {
            if w.out & 1 << n != 0 {
                for (sum, gain) in frame.iter_mut().zip(levels[n]) {
                    *sum += (((made[n] >> 16) * gain) >> 16) as i32;
                }
            }
        }
    }
}

/// A run of samples of a slot that plays the external memory. True when the voice passed its end.
fn pcm(
    slot: &mut Slot,
    voice: &PcmVoice,
    memory: &[u8],
    tables: &Tables,
    out: &mut [[i32; 4]],
) -> bool {
    let levels = channels(slot, tables);
    let end = u64::from(voice.end) << 16;
    let mut ended = false;
    for frame in out {
        if slot.phase == Phase::Off {
            break;
        }
        if slot.pos >= end + UNIT {
            ended = true;
            // The loop is as long as the difference of the two addresses.
            let start = u64::from(voice.repeat) << 16;
            if start < end {
                let long = end - start;
                slot.pos = start + (slot.pos - start - UNIT) % long + UNIT;
            }
            slot.pos = slot.pos.min(end);
        }
        let sample = voice.sample(memory, (slot.pos >> 16) as u32);
        slot.step_envelope();
        slot.step_lfo();
        let made = (i64::from(sample) * i64::from(slot.gain(tables))) >> 16;
        for (sum, gain) in frame.iter_mut().zip(levels) {
            *sum += ((made * gain) >> 16) as i32;
        }
        slot.advance(tables);
    }
    ended
}

/// One sample of position.
const UNIT: u64 = 1 << 16;

/// Adds a run of samples of group `g` (its `slots` 1 to 4, and the voices they play) to `out`;
/// the voices that passed their end, a bit a slot.
pub(crate) fn group(
    mut slots: [&mut Slot; 4],
    sync: Sync,
    voices: Option<[&PcmVoice; 4]>,
    memory: &[u8],
    tables: &Tables,
    out: &mut [[i32; 4]],
) -> u8 {
    if slots.iter().all(|s| s.phase == Phase::Off) {
        return 0;
    }
    let mut ended = 0;
    let mut play = |n: usize, slot: &mut Slot, out: &mut [[i32; 4]]| {
        if slot.phase != Phase::Off
            && slot.regs.waveform == EXTERNAL
            && let Some(voices) = voices
            && pcm(slot, voices[n], memory, tables, out)
        {
            ended |= 1 << n;
        }
    };
    match sync {
        Sync::Four => {
            let w = FOUR[usize::from(slots[0].regs.algorithm & 15)];
            fm(slots, w, tables, out);
        }
        Sync::TwoTwo => {
            let [a, b, c, d] = slots;
            let (mut spare, mut other) = (Slot::default(), Slot::default());
            let w = TWO[usize::from(a.regs.algorithm & 3)];
            fm([a, &mut spare, c, &mut other], w, tables, out);
            let w = TWO[usize::from(b.regs.algorithm & 3)];
            fm([b, &mut spare, d, &mut other], w, tables, out);
        }
        Sync::ThreePcm => {
            play(3, slots[3], out);
            let w = THREE[usize::from(slots[0].regs.algorithm & 7)];
            let [a, b, c, _] = slots;
            fm([a, b, c, &mut Slot::default()], w, tables, out);
        }
        Sync::Pcm => {
            for (n, slot) in slots.iter_mut().enumerate() {
                play(n, slot, out);
            }
        }
    }
    ended
}
