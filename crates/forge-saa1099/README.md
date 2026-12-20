# forge-saa1099

The Philips SAA1099, a stereo sound generator with six tone channels, two noise generators and two
envelope generators, for any machine that has one. It is our own implementation, under MPL-2.0.

## What it rests on

| Document | Author | Terms | Used for |
|---|---|---|---|
| SAA1099 *Stereo sound generator for sound effects and music synthesis*, data sheet | Philips Semiconductors | Manufacturer technical document; facts taken as remembered, not copied | the registers, the tone frequency `15625 * 2^octave / (511 - n)` Hz at 8 MHz, the noise rates, the mixer, the amplitude and envelope formats |
| Measurements of the chip by the Sam Coupé community | Dave Hooper and others | Facts taken as remembered | the noise generator's 18-bit shift register, the half level of a tone mixed with noise, the envelopes stepping at each half period of their tone |

## What it does not use

No other emulator's source code was read for it.

## What is not settled

The level of a channel whose envelope runs while its tone and noise are both off (silent here), and
the analogue output. `step` gives a sample every 128 clocks (62.5 kHz at 8 MHz).
