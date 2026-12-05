# forge-opll-patches

The instruments built into Yamaha's YM2413 (OPLL), the FM sound chip of the
Japanese Master System: its 15 melodic instruments and the 3 that its rhythm
mode plays, as one table, `YM2413`. The 3 rhythm instruments are all zero for
now (see below). Each instrument is the 8 bytes that registers $00 to $07 hold
for the user's instrument, in the layout of Yamaha's manual, in the order that
`forge-ym2413` uses.

forge's YM2413 is written from scratch. This table is the one part of it that is
ported, and this crate holds nothing else.

## Source and credit

The 15 melodic instruments are from the YM2413 set of
[emu2413](https://github.com/digital-sound-antiques/emu2413) by
**Mitsutaka Okazaki**, tag `1.7.0`, commit
`01e190e16480cc957ac9895100884aaba39ca2bc`. Its author describes this set as
"clean room guessed": estimated from recordings of a real YM2413B. The values
are his work, as he published them.

emu2413 keeps the instruments in 19 rows of the same 8 bytes: row 0 is the
user instrument (all zero), rows 1 to 15 the melodic instruments and rows 16
to 18 the rhythm instruments. Row 0 is left out, and rows 1 to 15 are copied
unchanged.

## The rhythm instruments are silent

emu2413 marks its three rhythm rows "(from VRC7)": they come from a readout of
the VRC7's ROM, which the from-scratch rules do not use. They are not
ported, and the table's three rhythm rows are zero, so the YM2413's rhythm
sounds are silent until a source that fits the rules is found.

## License

The 15 melodic rows, the only part that is ported, are under the MIT license,
`Copyright (c) 2001-2019 Mitsutaka Okazaki`: its full text is in
[LICENSE-emu2413](LICENSE-emu2413) and at the top of `src/lib.rs`. The rest of
the crate, the zero rhythm rows included, is forge's own, under the MPL-2.0.
The crate as a whole is `MPL-2.0 AND MIT`.
