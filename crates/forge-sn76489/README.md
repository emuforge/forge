# forge-sn76489

The SN76489 sound chip, Texas Instruments' SN76489AN and the version that Sega built into the video
chips of the Mark III, Master System, Game Gear and Mega Drive. It is our own implementation, written
from public documentation under MPL-2.0, and knows no console. sgemu and msemu use it, and
[sgemu's `docs/hw/psg.md`](https://github.com/emuforge/sgemu/blob/main/docs/hw/psg.md) explains the chip.

## What it rests on

Facts are taken from these documents. Their text, code and tables are not copied: the volume levels
are computed from the documented 2 dB per step, and each rule in the code names its source.

| Document | Author | Where | License | Used for |
|---|---|---|---|---|
| SN76489AN data sheet | Texas Instruments, Semiconductor Group | a scan at [whtech.com](https://ftp.whtech.com/datasheets%20and%20manuals/Datasheets%20-%20TI/SN76489.pdf) | none stated; TI's | the step of 16 input clocks, the tone counters and their frequency (section 1), the noise rates and kinds (section 2, tables 2 and 3), the attenuation bits (table 1), the byte formats (sections 4 to 6), READY (section 7 and the note on page 1), the free-running noise divider (block diagram), the output stage (figure 2) |
| [SN76489](https://www.smspower.org/Development/SN76489) | Maxim, from his research and John Kortink's first results; noise data from John Kortink, Charles MacDonald and Daniel Bienvenu; parity method credited to finaldave | SMS Power! development wiki | none stated | data bytes to each register, the noise register of each kind (width, taps, reset value), periods 0 and 1, power-on state, the Game Gear's stereo register, the advice on centring the output |
| SN76489 notes (21 April 2003) | Maxim | SMS Power! (`uploads/Development/SN76489-20030421.txt`) | none stated | the same, in its earlier form: the tests behind the write protocol and the noise reset |
| Sega SC-3000H hardware notes (2004-07-29), sections 2 and 7 | Charles MacDonald | SMS Power! | none stated; credit the author, do not re-host | the clock (crystal / 3), READY wired to the Z80's /WAIT, the chip not being reset at power on |
| [SN76489/Sega PSG and CPU waits](https://www.smspower.org/forums/17233-SN76489SegaPSGAndCPUWaits) (2018) | Maxim, sverx, Tom Harte, Charles MacDonald | SMS Power! forums | none stated | MacDonald's test that an SC-3000 holds the Z80 on each write; that Sega's integrated chip does not (MacDonald, and Tom Harte from the Master System's schematic) |

Thanks to all of them, and to SMS Power!, which keeps this research in one place.

## What it does not use

- The source of any other emulator, or of any SN76489 core in any language (HDL too). Only the
  documents above.
- The example code and the volume table on SMS Power!'s page: the code here is our own, and the
  table is computed.
- Any console's ROM or BIOS, and any leaked or confidential document.

## What is not settled

`docs/hw/psg.md`, "Gaps and guesses", lists every guess: TI's chip with a period of 0 or 1, the
counters with a period of 0, which bit the noise plays (the sources differ by one shift), TI's
power-on state, when a byte takes effect, the exact READY time, and the analogue side (filters,
the Master System II's clipping, the level against FM), which is not emulated.
