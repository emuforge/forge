# forge-pokey

Our own implementation of the Atari POKEY (C012294) I/O and sound chip:
four programmable audio/timer channels (with 16-bit joining, 1.79 MHz/64 kHz/15 kHz
clocks, 4/5/9/17-bit polynomial generators, high-pass filters, and timer IRQs),
hardware random number generator (`RANDOM`), 8 analog pot counters (`POT0..POT7`),
and keypad/keyboard scanner (`KBCODE`, `SKSTAT`).

## What it rests on

Written from public hardware documentation and from no emulator's source:

- Atari, *Atari 400/800 Hardware Manual* (1982): POKEY register layout, clock
  dividers, polynomial counters, pot scan, keyboard scan, and IRQ mask/status.
- Avery Lee, *Altirra Hardware Reference Manual* (POKEY chapter, facts only —
  never appendix F.2).

Where those leave a number open, it is measured from outside on MAME 0.289 running a test program
(no source read): the resistance of each volume bit (`VOLUME_OHMS`), and which level of the 5-bit
counter lets a channel's clock through.

## Use

`tick(cycles)` may be called with any number of cycles: the result is the same, and it costs only
what changes in them. `set_output(clock, divider, load)` gives a board's sample rate and the circuit on
the audio output (`Load`): a pull-up resistor with a capacitor, an op-amp, or plain linear levels.
