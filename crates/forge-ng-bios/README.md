# forge-ng-bios

Open-source built-in BIOS, SFIX system font, and SM1 Z80 sound driver replacements for SNK Neo Geo MVS, AES, and Neo Geo CD / CDZ, under MPL-2.0. Lifted from `emuforge/ngemu` (`ng-bios`) so both `ngemu` and `cabemu` can boot Neo Geo games without requiring proprietary BIOS dumps.

- **Programmatically assembled in Rust** (`asm68k.rs`, `mvs_aes.rs`, `cd.rs`, `sfix.rs`, `sm1.rs`) with zero dependencies and `#![forbid(unsafe_code)]`.
- **Zero proprietary SNK ROM bytes:** never disassembled; based on public documentation and boundary-only observations via `forge-firmware`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| NeoGeo Development Wiki (`wiki.neogeodev.org`) | its contributors | public documentation; facts taken | Documented MVS/AES/CD BIOS entry points, work RAM variables, SFIX layout, SM1 sound command protocol |

## What it does not use

No SNK BIOS, SFIX, or SM1 ROM bytes or disassemblies, and no other emulator's source code.
