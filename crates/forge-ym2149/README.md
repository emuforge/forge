# forge-ym2149

General Instrument's AY-3-8910 / AY-3-8914 / AY-3-8917 PSG and Yamaha's YM2149F SSG: three square
channels, a 17-bit LFSR noise generator, an envelope generator, and two 8-bit I/O ports, mixed into
one level. It knows no console: it is clocked by whatever drives it, and gives a level where one
channel at its loudest is 1.0. It is our own implementation, written from public documents under
MPL-2.0.

Supported variants (`Chip`):

- **`Chip::Ym2149`:** Yamaha YM2149F with SEL low (16 input clocks per step), 32-step envelope,
  5-bit 1.5 dB/step DAC, standard AY/YM register order (`R0`–`R15`), period 0 = 1.
- **`Chip::Ay38910`:** General Instrument AY-3-8910 / AY-3-8912 / AY-3-8917 (8 input clocks per
  half-step), 16-step envelope, 4-bit 3 dB/step DAC, standard AY register order, period 0 = 1, and
  direction-gated I/O ports A and B.
- **`Chip::Ay38914`:** General Instrument AY-3-8914 (used in the Mattel Intellivision): 8 input
  clocks per half-step, 16-step envelope, 4-bit 3 dB/step DAC, AY-3-8914 register order (`R0`–`R15`),
  6-bit volume/envelope shift registers (`R11`–`R13`), period 0 = max (`4096` / `32` / `65536`),
  and direction-gated I/O ports A and B.

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| NESdev Wiki: "Sunsoft 5B audio" | its contributors, with the forum's measurements of a 5B that it cites | <https://www.nesdev.org/wiki/Sunsoft_5B_audio> | none stated; facts taken | YM2149F registers, tone, noise 17-bit LFSR, 32-step envelope shapes, 1.5 dB/step DAC curve and mix |
| *AY-3-8910 / AY-3-8912 Programmable Sound Generator Data Manual* | General Instrument Corporation | public datasheet | facts taken | AY-3-891x clock dividers (`/16` tone/noise, `/256` envelope), 16-step envelope, 3 dB/step DAC, I/O port direction |
| Intellivision Wiki: PSG (AY-3-8914) | Intellivision community contributors | <https://wiki.intellivision.us> | facts taken | AY-3-8914 register map (`$01F0`–`$01FF`), 6-bit volume/envelope shift modes, period-0 maximum count |

## What it does not use

No other emulator's source or chip model of the YM2149 or the AY-3-891x family, in any language or
form.
