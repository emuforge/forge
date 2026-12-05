# forge-ym2413

Yamaha's YM2413 (OPLL), the FM sound chip of the Japanese Master System, the Mark III's FM Sound
Unit and MSX-MUSIC, and the core of Konami's VRC7: nine FM channels of two operators, or six and
five rhythm sounds. It is our own implementation, written from public documentation and
measurements under MPL-2.0, and knows no console. msemu and nesemu use it.
[msemu's `docs/hw/fm.md`](https://github.com/emuforge/msemu/blob/main/docs/hw/fm.md) explains the
chip.

**The 15 built-in instruments and the 3 rhythm instruments are not here.** They are in the chip's
ROM, and they come in as data through `Patches` (`Opll::new(&Patches)`) from a crate of their own:
`forge-opll-patches` for the YM2413 (ported by another person from a source that the owner chose,
under its own license and credit), or a table of another chip of its family, such as the VRC7.
Who wrote this crate did not read that source or any table of those values, and the tests use
instruments that are made up.

## What it rests on

Facts are taken from these documents. Their text, code and tables are not copied: the log-sine,
exponent and key scale tables are computed from formulas, and each rule in the code names its
source and section.

| Document | Author | Where | License | Used for |
|---|---|---|---|---|
| YM2413 Application Manual (OPLL), HTML conversion | Yamaha; converted by Maxim | [SMS Power!](https://www.smspower.org/maxim/Documents/YM2413ApplicationManual) | none stated; Yamaha's | the register map, the bus and its waits (12 and 84 clocks), the rate formula and key scale (`RATE = 4 × R + Rks`, R = 0 is 0), TL, KSL, the volume, SUS ("RR … will be 5"), EG-TYP, the rhythm mode's registers and volumes, rhythm sounds put out twice, the IC clearing the registers |
| YM2413 data sheet (April 1986) | Yamaha (Nippon Gakki) | [bitsavers](https://bitsavers.mirrorservice.org/components/yamaha/YM2413_198604.pdf) | none stated; Yamaha's | looked at only for what the manual says too; its timing table is in the scan's pictures and was not read |
| YM2413 reverse-engineering notes, `results/*.txt` and `results/rhythm/rhythm.md` (2015 to 2020) | the openMSX team's work in andete's repository (the notes are in the first person; one is signed "Wouter"), with help that they credit to a friend who designs chips, Laurens Holst (Grauw) and others | [github.com/andete/ym2413](https://github.com/andete/ym2413) | none stated: facts only, with credit | nearly everything that the manual does not say, measured on a real YM2413 with an ADC: the DAC's 511 levels and ±0; the 1,024-step sine; the 10.9-bit phase counter and its step; the log-sine and exponent tables and how they are used; the volume, TL and envelope steps (16 per 0.375 dB); 128 envelope levels; the rate timing, the global counter and the four step patterns; the attack curve (formulas 1 to 4) and its fast rates; the fast decay rates; damp, sustain, release and how the modulator differs; KSL and KSR as measured; the tremolo triangle; the vibrato steps; how the modulator drives the carrier, one sample behind; feedback; silence from envelope level 124; the attenuation clipped at 127; the half-sine's −0; the register aliases; the rhythm sounds' operators, phases and noise register |
| "OPLx decapsulated" | Matthew Gambrell and Olli Niemitalo | a Google document (not read: it refuses automated reading) | none stated | the formulas of the OPL2 and OPL3 log-sine and exponent ROMs, which andete's notes give and found to hold on the YM2413 |

Thanks to all of them, and to SMS Power!, which keeps the manual.

## What it does not use

- The source of any other emulator or chip model of the YM2413 or of any OPL chip (emu2413, ymfm,
  Nuked-OPLL, MAME, openMSX, any emulator of these consoles, any HDL), in any language.
- The C++ programs in andete's repository (`*.cc`, `tables.hh`): they are a chip model. Only his
  notes were read. Where his notes quote another emulator's code or compare with it, only what he
  measured on the chip is taken, and the one place where this crate follows a choice that rests on
  such a comparison alone (which operator's phase bit the snare drum uses) is marked a guess.
- Any table of the built-in instruments, from any document, forum, emulator or VRC7 dump. The tables
  of instrument settings in andete's `rhythm.md` were skipped when it was read.
- Die photographs, any console's ROM or BIOS, and any leaked or confidential document.

## What is not settled

msemu's `docs/hw/fm.md`, "Gaps and guesses", lists every guess: the order of things inside a sample, the
state at power on, where the slow pieces of the counter's cycle fall, which operator's bit the snare
drum uses, whether the attack rate's "15" is the register or the effective rate, the first decay step
when AR equals DR, switching rhythm mode while sounds play, the test register, the mix of the two
output pins, and the analogue side.
