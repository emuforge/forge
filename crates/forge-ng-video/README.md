# forge-ng-video

SNK Neo Geo LSPC / LSPC2 video processor, palette RAM, and mathematically generated L0 vertical sprite-shrink table, written from public documentation under MPL-2.0. Lifted from `emuforge/ngemu` (`ng-video`) so Neo Geo MVS/AES/CD emulators share one video implementation.

- **320x224 active display** over 264 scanlines, 381 hardware sprite slots (up to 96 sprites per scanline), sticky sprite chaining, horizontal and vertical shrinking, auto-animation, and fix layer rendering.
- **Dual palette banks** with dark/shadow bit support (`palette.rs`).
- **Generated L0 shrink table** (`shrink.rs`) with no proprietary SNK ROM bytes.
- **Safe Rust (`#![forbid(unsafe_code)]`)** and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| NeoGeo Development Wiki (`wiki.neogeodev.org`) | its contributors | public documentation; facts taken | LSPC2 display timing, sprite/fix formats, sprite shrinking, palette RAM, L0 table behavior, memory-mapped registers |

## What it does not use

No other emulator's source code, no HDL/FPGA cores, and no proprietary SNK L0 ROM bytes.
