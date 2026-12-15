# forge-ym2151

Yamaha YM2151 (OPM) 8-channel, 4-operator FM synthesizer, written from scratch from public documentation under MPL-2.0.

- **8-channel, 4-operator stereo FM synthesis** with all 8 Yamaha OPM algorithms, M1 feedback, KC/KF pitch encoding, DT1/DT2 detune, and per-channel L/R stereo panning.
- **LFO** with 8-bit frequency (`LFRQ`), 4 waveforms (sawtooth, square, triangle, noise), AMD/PMD depth registers, and per-channel AMS/PMS sensitivity.
- **Noise generator** replacing Channel 7 Operator 4 (`C2`) when enabled (`$0F`).
- **Timer A (10-bit) and Timer B (8-bit)** with IRQ status flags and CSM mode, plus external `CT1`/`CT2` output pins.
- **Safe Rust (`#![forbid(unsafe_code)]`)**, zero per-sample heap allocations, and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *YM2151 FM Operator Type-M (OPM) Application Manual* | Yamaha | public documentation; facts taken | Register map, KC/KF pitch table, DT1/DT2 detune, operator slots, LFO waveforms and modulation, noise generator, timers A/B, status register, CT1/CT2 |

## What it does not use

No other emulator's source code or YM2151 chip model in any language or form, and no HDL/FPGA cores.
