# forge-ym2203

Yamaha YM2203 (OPN) 3-channel FM + 3-channel SSG synthesizer, written from scratch from public documentation under MPL-2.0.

- **3-channel, 4-operator FM synthesis** (`fm.rs`) with all 8 Yamaha OPN algorithms, Op1 feedback, Channel 3 3-slot independent frequency mode (`$A8..$AA` / `$AC..$AE`), SSG-EG, and CSM mode.
- **3-channel SSG** reusing `forge-ym2149` (`Ym2149`), with direction-gated I/O ports A (`$0E`) and B (`$0F`).
- **Timer A (10-bit) and Timer B (8-bit)** with IRQ status flags (`$24..$27`).
- **Clock prescaler registers** (`$2D`, `$2E`, `$2F`) selecting `1/6`, `1/3`, and `1/2` FM dividers alongside `1/4`, `1/2`, and `1/1` SSG dividers.
- **Safe Rust (`#![forbid(unsafe_code)]`)**, zero per-sample heap allocations, and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *YM2203 FM Operator Type-N (OPN) Application Manual* | Yamaha | public documentation; facts taken | Register map, FM operator/envelope math, 3-slot channel 3 frequency mapping, prescaler registers (`$2D`/`$2E`/`$2F`), timers A/B, status register, SSG I/O ports |

## What it does not use

No other emulator's source code or YM2203 chip model in any language or form, and no HDL/FPGA cores.
