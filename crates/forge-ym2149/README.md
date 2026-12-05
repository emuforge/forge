# forge-ym2149

Yamaha's YM2149F SSG, a relative of General Instrument's AY-3-8910 PSG: three square channels, a
noise generator and an envelope generator, mixed into one level. It knows no console. No published
emulator uses it yet: a rewrite of nesemu from scratch, which is not published, was made with it, for the Sunsoft 5B, a Famicom cartridge chip that has one inside. It is our own implementation,
written from public documents under MPL-2.0.

**It has what the 5B has:** the YM2149's 32-step envelope and 5-bit levels on a logarithmic DAC of
1.5 dB a step, with its SEL pin low (16 input clocks a step). R14 and R15 are kept and read back, and
drive no I/O ports. The AY-3-8910's 16-step envelope and its DAC, SEL high and the I/O ports are not
here yet: the next machine that has one of these chips adds them.

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| NESdev Wiki: "Sunsoft 5B audio" | its contributors, with the forum's measurements of a 5B that it cites | <https://www.nesdev.org/wiki/Sunsoft_5B_audio> | none stated; facts taken | every rule: the registers and their bits, tone, noise and its 17-bit shift register, the envelope's shapes, the DAC's curve and the mix |

Each rule names its section. A rule that the page leaves open says that it is a guess.

## What it does not use

No other emulator's source or chip model of the YM2149 or the AY-3-8910, in any language or form.
