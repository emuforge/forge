//! The parameter ROM: what each index of a frame stands for (TI's data manuals and patents).

/// What differs from one chip to another: the parameter ROM without the widths of its indices.
#[derive(Debug)]
pub struct Tables {
    /// Energy, by 4 bits. Index 0 is a silent frame and 15 the stop code.
    pub energy: [i16; 16],
    /// Pitch periods in samples. Index 0 is an unvoiced frame.
    pub pitch: &'static [i16],
    /// The reflection coefficients in 1/512ths, `K1` first.
    pub k: [&'static [i16]; 10],
    /// The voiced excitation.
    pub chirp: &'static [i8],
}

/// The TMS5110A's tables.
pub static TMS5110A: Tables = Tables { energy: ENERGY, pitch: &PITCH_5110A, k: K, chirp: &CHIRP };

/// The TMS5220's and the TMS5220C's tables.
pub static TMS5220: Tables = Tables { energy: ENERGY, pitch: &PITCH_5220, k: K, chirp: &CHIRP };

/// Energy (4 bits). Index 0 is a silent frame and 15 the stop code.
pub const ENERGY: [i16; 16] = [0, 1, 2, 3, 4, 6, 8, 11, 16, 23, 33, 47, 63, 85, 114, 0];

/// The energy index that ends speech.
pub const STOP: u8 = 15;

/// The TMS5110A's pitch periods in samples (5 bits). Index 0 is an unvoiced frame.
pub const PITCH_5110A: [i16; 32] = [
    0, 15, 16, 17, 19, 21, 22, 25, 26, 29, 32, 36, 40, 42, 46, 50, 55, 60, 64, 68, 72, 76, 80, 84,
    86, 93, 101, 110, 120, 132, 144, 159,
];

/// The TMS5220's pitch periods in samples (6 bits). Index 0 is an unvoiced frame.
pub const PITCH_5220: [i16; 64] = [
    0, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37,
    38, 39, 40, 41, 42, 44, 46, 48, 50, 52, 53, 56, 58, 60, 62, 65, 68, 70, 72, 76, 78, 80, 84, 86,
    91, 94, 98, 101, 105, 109, 114, 118, 122, 127, 132, 137, 142, 148, 153, 159,
];

/// Bits of each reflection coefficient's index, `K1` first.
pub const K_BITS: [u8; 10] = [5, 5, 4, 4, 4, 4, 4, 3, 3, 3];

/// The reflection coefficients in 1/512ths, `K1` first.
pub const K: [&[i16]; 10] = [
    &[
        -501, -498, -497, -495, -493, -491, -488, -482, -478, -474, -469, -464, -459, -452, -445,
        -437, -412, -380, -339, -288, -227, -158, -81, -1, 80, 157, 226, 287, 337, 379, 411, 436,
    ],
    &[
        -328, -303, -274, -244, -211, -175, -138, -99, -59, -18, 24, 64, 105, 143, 180, 215, 248,
        278, 306, 331, 354, 374, 392, 408, 422, 435, 445, 455, 463, 470, 476, 506,
    ],
    &[-441, -387, -333, -279, -225, -171, -117, -63, -9, 45, 98, 152, 206, 260, 314, 368],
    &[-328, -273, -217, -161, -106, -50, 5, 61, 116, 172, 228, 283, 339, 394, 450, 506],
    &[-328, -282, -235, -189, -142, -96, -50, -3, 43, 90, 136, 182, 229, 275, 322, 368],
    &[-256, -212, -168, -123, -79, -35, 10, 54, 98, 143, 187, 232, 276, 320, 365, 409],
    &[-308, -260, -212, -164, -117, -69, -21, 27, 75, 122, 170, 218, 266, 314, 361, 409],
    &[-256, -161, -66, 29, 124, 219, 314, 409],
    &[-256, -176, -96, -15, 65, 146, 226, 307],
    &[-205, -132, -59, 14, 87, 160, 234, 307],
];

/// The voiced excitation: one value a sample from the start of each pitch period. It is 0 from
/// the end of the table on.
pub const CHIRP: [i8; 21] = [
    0x00, 0x03, 0x0F, 0x28, 0x4C, 0x6C, 0x71, 0x50, 0x25, 0x26, 0x4C, 0x44, 0x1A, 0x32, 0x3B, 0x13,
    0x37, 0x1A, 0x25, 0x1F, 0x1D,
];

/// How far a value moves towards its target in each eighth of a frame, as a right shift of
/// the distance: all of it at step 0, then 1/8, 1/8, 1/8, 1/4, 1/4, 1/2, 1/2.
pub const STEP_SHIFT: [u8; 8] = [0, 3, 3, 3, 2, 2, 1, 1];
