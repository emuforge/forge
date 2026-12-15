# forge-ym2610

Yamaha YM2610 (OPNB) audio synthesizer, written from public documentation under MPL-2.0. Lifted from `emuforge/ngemu` (`ng-ym2610`) so every emuforge emulator that uses a YM2610 can share it.

- **4-channel, 4-operator FM synthesis** (`fm.rs`) with LFO and channel 2 3-slot mode.
- **3-channel SSG** reusing `forge-ym2149` (`Ym2149`).
- **6-channel fixed-rate (18.5 kHz) ADPCM-A** and **1-channel variable-rate Delta-T ADPCM-B** (`adpcm.rs`).
- **Timer A (10-bit) and Timer B (8-bit)** driving IRQ status flags.
- **Safe Rust (`#![forbid(unsafe_code)]`)** and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| Yamaha OPN / OPNB (YM2610) application notes and technical documentation | Yamaha | public documentation; facts taken | Register map, FM operator/envelope math, timers, ADPCM-A and ADPCM-B formats |
| NeoGeo Development Wiki (`wiki.neogeodev.org`) | its contributors | public documentation; facts taken | YM2610 clocking (`8 MHz / 144`), port wiring, status flags |

## What it does not use

No other emulator's source code or YM2610 chip model in any language or form, and no HDL/FPGA cores.
