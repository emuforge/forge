# forge-msm5232

OKI MSM5232 tone generator: eight voices in two groups, each a square wave at four octaves or noise,
with an envelope of its own capacitor. From scratch, MPL-2.0.

`Msm5232::step` gives a sample every 32 clocks, with each output averaged over it.

## What it rests on

| Source | Used for |
|---|---|
| OKI, *MSM5232RS* data sheet | Registers, the two groups, the 16, 8, 4 and 2 foot outputs, the capacitors |
| MAME 0.289's chip, run and listened to, one register written at a time (its source was not read) | Everything measured below |

Measured at 2 MHz with 1 µF, on the board of The FairyLand Story:

- **Notes**: a counter whose first bit has a period of 253, 478, 451, 426, 402, 379, 358, 338, 319,
  301, 284 or 268 clocks, and whose higher bits are the octaves below. The 16 foot output of codes `$49`
  to `$53` is the second bit, and of each octave below it one bit higher; note 253 is the last of the
  octave below. Where an output asks for a bit below the first, it gets the first. Codes `$55` and
  `$56` play as `$54`, and `$57` as a count of 13.
- **Noise** (codes `$58` up): a bit every 128 clocks, the exclusive-or of those 14 and 17 before it
  (checked on 23,487 bits). It is the 2 foot output; the others divide its rising edges.
- **Attack**: 0.922 ms, doubled by the code up to five times; codes 6 and 7 repeat 4 and 5.
- **Decay**: 18.44 ms for codes 0 to 7 and 107.05 ms for 8 to 15, doubled in the same way.
- **Control bit 4** sustains: a held key stays at full level, and discharges at the decay's speed
  after it. Without it the attack turns at 80% into the decay, and a key let go discharges with code 0.

## Limits

- Control bit 5 changed nothing in any measurement and does nothing here.
- Envelope times at other clocks are scaled with the clock, which was not measured.
- In MAME, writing a pitch with the key up and then the control with sustain set starts the voice.
  Here a voice without its key stays quiet. No data sheet or board was at hand to say which is right.
- The solo pins are the last voice's 16 and 8 foot outputs while its key is down, without its envelope,
  and the noise pin is the noise's bit. This was neither measured nor checked against the data sheet.
