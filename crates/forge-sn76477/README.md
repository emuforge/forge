# forge-sn76477

Texas Instruments' SN76477 complex sound generator, for any machine that wires one up: the
super-low-frequency and voltage-controlled oscillators, the noise generator with its filter, the
mixer, the one-shot, the envelope and the output amplifier, all set by the resistors and capacitors
around the chip. It rests on TI's *SN76477 Complex Sound Generator* data sheet (1978) and the formulas
in it.

What the data sheet leaves open is named in the code: the length and taps of the noise register, and
the shape of the envelope, which were chosen to sound like recordings of the chip.
