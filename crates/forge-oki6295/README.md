# forge-oki6295

OKI MSM6295 4-channel 4-bit ADPCM voice synthesizer, written from scratch from public documentation under MPL-2.0.

- **4 independent ADPCM channels** decoding 4-bit OKI/Dialogic ADPCM nibbles (MSB nibble first) with 49-step adaptive quantizer and 12-bit signed predictor clamping (`-2048..=2047`).
- **Phrase table ROM decoder** reading 24-bit big-endian start and stop pointers from the 128-phrase external voice ROM table (`0x00000..=0x003FF`), masked to the 18-bit (`256 KiB`) address bus.
- **9-step hardware attenuation table** (`0 dB` to `-24 dB` in ~3 dB steps) and 4-channel busy status bitmask.
- **Pin 7 (`SS`) divider selection** (`132` clocks/sample high, `165` clocks/sample low).
- **Safe Rust (`#![forbid(unsafe_code)]`)**, zero per-sample heap allocations, and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *MSM6295 4-Channel Mixing ADPCM Voice Synthesis LSI Datasheet* | OKI Semiconductor | public documentation; facts taken | 2-byte play/stop command protocol, 8-byte phrase table layout, 49-entry ADPCM step table, index adjustments, 9-level attenuation table, Pin 7 (`SS`) dividers (`132` / `165`), channel busy flags |

## What it does not use

No other emulator's source code or MSM6295 chip model in any language or form, and no HDL/FPGA cores.
