# forge-tia

Our own implementation of the Atari Television Interface Adapter (TIA):
playfield, two players, two missiles, ball, HMOVE horizontal motion, 15
hardware collision latches, two-channel polynomial audio, and paddle/fire
inputs. Supports both full Atari 2600 video + sound and Atari 7800 audio/input
mode.

## What it rests on

Written from public hardware documentation and from no emulator's source:

- Andrew Towers, *Atari 2600 TIA Hardware Notes* (derived from the TIA
  schematics): horizontal counters, HBLANK, HMOVE extra clocking, player/missile
  reset delays, vertical delay latches, and collision matrix.
- Steve Wright, *Stella Programmer's Guide* (1979), for register addresses,
  control bits, and audio waveform modes (facts only).
- NTSC YIQ and PAL YUV color-phase formulas for the 128-entry color palettes.
