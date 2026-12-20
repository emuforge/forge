# forge-hd38880

Hitachi's HD38880 speech synthesizer, for any machine that has one with its speech in its own ROMs.
The processor gives the chip an address and a start command over four data lines and two strobes,
and the chip speaks the phrase by itself.

No data sheet of the chip was at hand, and no other emulator's code for it was read. So some of this
crate is what the data proves, and some of it is a fit.

## What was found

In the speech ROMs of two arcade machines (SNK's Vanguard and Fantasy), by the statistics of their
bits, and in what their programs send to the chip:

- A phrase is a stream of bits, the lowest bit of each byte and of each value first.
- A frame is 20 ms. Its first 6 bits are the amplitude: 0 is a silent frame that has nothing more,
  and 63 ends the phrase. Any other frame has 49 bits: the amplitude, a repeat bit (never set by a
  phrase), 6 bits of pitch (0 is noise), 7 of K1, 5 of K2, and 3 each of K3 to K10.
- 27 of the 28 addresses known for the two machines lead to a phrase that ends at its stop code. The
  other one lies inside another phrase.
- The amplitude is linear, and it is the level of the output, not the strength of the source.
- A program sets two modes and the speed, gives an address of five 4-bit parts with the lowest
  first, and starts. The names of the commands are those in MAME's driver for the two machines
  (`src/mame/snk/snk6502_a.cpp`, BSD-3-Clause, Nicola Salmoria and Dan Boris), which plays
  recordings. They were taken as facts.

## What is estimated

- **The coefficient tables.** What the indices stand for is in the chip. The tables here are smooth
  curves, one for each coefficient, fitted so that the sounds of phrases whose words are known have
  their resonances where speech has them. The direction of the tables is sure: the other way round,
  the fit is far worse. Their exact values are not.
- **The pitch's scale** (the value and 20 samples at 8 kHz), the steps between two frames (eight),
  and the filter behind the lattice that takes back the pre-emphasis.
- **What a start does while the chip talks**: nothing, as in MAME. Vanguard sends a start in each
  picture for a while, and the phrase has to come once. It also sends one for another phrase a
  moment before the end of the first, which is lost this way, so the chip may do something else.

A person who knows the machines listened to the phrases made this way and judged the speech good. No
recording of the chip was compared.

## What is left out

The other forms of frames (96 bits, 10 ms, eight stages) and what uses them, the triangle wave as a
source, the external pitch, the chip's own ROM, and the commands that read. No data for them was at
hand.

## Tests

```sh
cargo test -p forge-hd38880
```

They need no ROM: frames, silence and the stop code, that the amplitude is the level for several
filters, the pitch period and the noise, the commands and their values, and a savestate.
