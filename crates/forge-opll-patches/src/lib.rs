// The 18 rows of the table `YM2413` below (the melodic instruments 1 to 15 and
// the 3 rhythm instruments) are ported from emu2413, and come under this notice:
//
// The MIT License (MIT)
//
// Copyright (c) 2001-2019 Mitsutaka Okazaki
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
//
// The rest of this file (this crate's documentation and its test) is forge's
// own, under the MPL-2.0.

//! The instruments built into Yamaha's YM2413 (OPLL): its 15 melodic
//! instruments and the 3 that its rhythm mode plays.
//!
//! This is the one part of forge's YM2413 that is ported; the chip itself
//! (`forge-ym2413`) is written from scratch. The 15 melodic instruments come
//! from [emu2413](https://github.com/digital-sound-antiques/emu2413) by
//! Mitsutaka Okazaki, tag `1.7.0`, commit
//! `01e190e16480cc957ac9895100884aaba39ca2bc`, under the MIT license
//! (`LICENSE-emu2413` beside this crate). They are from its YM2413 set only.
//! Its author describes this set as "clean room guessed": values estimated
//! from recordings of a real YM2413B. They are Mitsutaka Okazaki's work, as
//! he published it.
//!
//! **The 3 rhythm instruments are a guess.** No readout or measurement of the
//! YM2413's own was found. emu2413's rows for them, ported here unchanged, are
//! marked "(from VRC7)": they are the three drum instruments in the ROM of
//! Konami's VRC7, a derivative of the YM2413, which the VRC7 cannot play. The
//! NESdev Wiki ("VRC7 audio") calls them "believed" to be "an artifact from the
//! YM2413", and gives the snare drum's byte $07 as $48 on the YM2413 against
//! the VRC7's $68, without a source; the VRC7's $68 is kept, as emu2413 has it.
//! The owner of forge chose to use them, so that the rhythm sounds are heard.

#![forbid(unsafe_code)]

/// The YM2413's built-in instruments, in the order `forge-ym2413`'s `Patches`
/// has them: index 0 to 14 are instruments 1 to 15, then index 15 is the bass
/// drum, 16 the high hat (modulator) and snare drum (carrier), and 17 the
/// tom-tom (modulator) and top cymbal (carrier). The 3 rhythm rows are zero
/// (see the crate's documentation).
///
/// Each row is the 8 bytes that registers $00 to $07 hold for the user's
/// instrument, in the layout of Yamaha's manual: $00 and $01 are AM, VIB,
/// EG-TYP, KSR and MULT of the modulator and carrier; $02 is KSL and TL of the
/// modulator; $03 is KSL of the carrier, DC, DM and FB; $04 and $05 are AR and
/// DR; $06 and $07 are SL and RR.
///
/// emu2413 keeps the same 8 bytes per instrument, in the same order, in 19
/// rows: row 0 is the user instrument (all zero), rows 1 to 15 the melodic
/// instruments and rows 16 to 18 the rhythm instruments. Row 0 is left out
/// here, and rows 1 to 18 are copied unchanged.
pub const YM2413: [[u8; 8]; 18] = [
    [0x71, 0x61, 0x1e, 0x17, 0xd0, 0x78, 0x00, 0x17], // 1: violin
    [0x13, 0x41, 0x1a, 0x0d, 0xd8, 0xf7, 0x23, 0x13], // 2: guitar
    [0x13, 0x01, 0x99, 0x00, 0xf2, 0xc4, 0x21, 0x23], // 3: piano
    [0x11, 0x61, 0x0e, 0x07, 0x8d, 0x64, 0x70, 0x27], // 4: flute
    [0x32, 0x21, 0x1e, 0x06, 0xe1, 0x76, 0x01, 0x28], // 5: clarinet
    [0x31, 0x22, 0x16, 0x05, 0xe0, 0x71, 0x00, 0x18], // 6: oboe
    [0x21, 0x61, 0x1d, 0x07, 0x82, 0x81, 0x11, 0x07], // 7: trumpet
    [0x33, 0x21, 0x2d, 0x13, 0xb0, 0x70, 0x00, 0x07], // 8: organ
    [0x61, 0x61, 0x1b, 0x06, 0x64, 0x65, 0x10, 0x17], // 9: horn
    [0x41, 0x61, 0x0b, 0x18, 0x85, 0xf0, 0x81, 0x07], // 10: synthesizer
    [0x33, 0x01, 0x83, 0x11, 0xea, 0xef, 0x10, 0x04], // 11: harpsichord
    [0x17, 0xc1, 0x24, 0x07, 0xf8, 0xf8, 0x22, 0x12], // 12: vibraphone
    [0x61, 0x50, 0x0c, 0x05, 0xd2, 0xf5, 0x40, 0x42], // 13: synthesizer bass
    [0x01, 0x01, 0x55, 0x03, 0xe9, 0x90, 0x03, 0x02], // 14: acoustic bass
    [0x41, 0x41, 0x89, 0x03, 0xf1, 0xe4, 0xc0, 0x13], // 15: electric guitar
    // The rhythm instruments, "(from VRC7)" in emu2413: a guess (see the crate's
    // documentation).
    [0x01, 0x01, 0x18, 0x0f, 0xdf, 0xf8, 0x6a, 0x6d], // bass drum
    [0x01, 0x01, 0x00, 0x00, 0xc8, 0xd8, 0xa7, 0x68], // high hat / snare drum
    [0x05, 0x01, 0x00, 0x00, 0xf8, 0xaa, 0x59, 0x55], // tom-tom / top cymbal
];

#[cfg(test)]
mod tests {
    use super::YM2413;

    #[test]
    fn every_instrument_sounds() {
        assert_eq!(YM2413.len(), 18);
        for (index, patch) in YM2413.iter().enumerate() {
            assert_ne!(*patch, [0; 8], "instrument at index {index} is all zero");
            // An operator whose attack rate is 0 never sounds; every built-in
            // instrument's carrier ($05, upper four bits) sounds.
            assert_ne!(patch[5] >> 4, 0, "carrier of instrument at index {index} never attacks");
        }
    }
}
