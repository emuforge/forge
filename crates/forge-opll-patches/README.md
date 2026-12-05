# forge-opll-patches

The instruments built into Yamaha's YM2413 (OPLL), the FM sound chip of the
Japanese Master System: its 15 melodic instruments and the 3 that its rhythm
mode plays, as one table, `YM2413`. The 3 rhythm instruments are a guess (see
below). Each instrument is the 8 bytes that registers $00 to $07 hold
for the user's instrument, in the layout of Yamaha's manual, in the order that
`forge-ym2413` uses.

forge's YM2413 is written from scratch. This table is the one part of it that is
ported, and this crate holds nothing else.

## Source and credit

The 15 melodic and 3 rhythm instruments are from the YM2413 set of
[emu2413](https://github.com/digital-sound-antiques/emu2413) by
**Mitsutaka Okazaki**, tag `1.7.0`, commit
`01e190e16480cc957ac9895100884aaba39ca2bc`. Its author describes this set as
"clean room guessed": estimated from recordings of a real YM2413B. The values
are his work, as he published them.

emu2413 keeps the instruments in 19 rows of the same 8 bytes: row 0 is the
user instrument (all zero), rows 1 to 15 the melodic instruments and rows 16
to 18 the rhythm instruments. Row 0 is left out, and rows 1 to 18 are copied
unchanged.

## The rhythm instruments are a guess

No readout or measurement of the YM2413's own rhythm instruments was found.
emu2413 marks its three rhythm rows "(from VRC7)": they are the three drum
instruments in the ROM of Konami's VRC7, a derivative of the YM2413 that cannot
play them. The NESdev Wiki ("VRC7 audio") says they are "believed" to be "an
artifact from the YM2413", and gives the snare drum's byte $07 as $48 on the
YM2413 against the VRC7's $68, without a source; $68 is kept, as emu2413 has it.
They are used because the owner of forge chose to hear the rhythm sounds with
the best values there are, rather than none. A measurement of a real YM2413
would replace them.

## License

The 18 rows, the only part that is ported, are under the MIT license,
`Copyright (c) 2001-2019 Mitsutaka Okazaki`: its full text is in
[LICENSE-emu2413](LICENSE-emu2413) and at the top of `src/lib.rs`. The rest of
the crate is forge's own, under the MPL-2.0.
The crate as a whole is `MPL-2.0 AND MIT`.
