# forge-arm7tdmi

The ARM7TDMI (ARMv4T) processor for any emuforge machine that has one: the Game Boy Advance
(`gbaemu`), Atari 2600 Harmony/Melody cartridges (`at00emu`), and future consoles.

- **Full ARM and Thumb instruction sets**, register banking across all seven privilege modes,
  3-stage pipeline (`prefetch[0..2]`), cycle timing with sequential/non-sequential waitstates
  and prefetch stall hooks.
- **Zero dynamic dispatch:** execution is generic over `ArmBus`, so memory fetches, waitstates,
  and interrupts inline directly into the tight execution loop.
- **Safe Rust (`#![forbid(unsafe_code)]`)** and deterministic savestates via `forge-state`.

## Attribution

Ported from [mGBA](https://github.com/mgba-emu/mgba) (`src/arm/arm.c`, `src/arm/isa-arm.c`,
`src/arm/isa-thumb.c`, and `include/mgba/internal/arm/*`) at commit
`c0cc8c24d12c43e1a5b36ff1aee52de10ba0dcc0`, by Jeffrey Pfau and contributors, under the
Mozilla Public License Version 2.0.
