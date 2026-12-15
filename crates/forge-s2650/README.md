# forge-s2650

The Signetics 2650 / 2650A microprocessor, for any machine that has one. It is our own
implementation written from scratch from public Signetics documentation, under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *Signetics 2650 Microprocessor Manual* | Signetics Corporation | Manufacturer technical manual; facts taken | Complete 256-opcode encoding map, 15-bit paged addressing and 13-bit page-wrap rules, addressing modes (register, immediate, relative, zero-page relative, absolute, post-indexed indirect, auto-increment/decrement), 8-level Return Address Stack (`RAS`), `PSU`/`PSL` flag definitions, inverted-borrow `SUB`, `WC`/`COM`/`RS` behavior, `RRL`/`RRR`, `DAR` BCD adjustment, I/O instructions (`REDD`/`WRTD`/`REDC`/`WRTC`/`REDE`/`WRTE`), `Sense`/`Flag` pins, `HALT`, `RETC`/`RETE`, and vectored interrupts |
| *Signetics 2650A Microprocessor Datasheet* | Signetics Corporation | Manufacturer datasheet; facts taken | 2650 / 2650A processor cycle timing (1 processor cycle = 3 external clock periods, 2/3/4 base cycles plus 2 indirect cycles) and reset register state |

## What it does not use

No other emulator's source code (MAME, FBNeo, Raine, or any third-party 2650 core in any language
or HDL) was read or consulted.

## Tests

```sh
cargo test -p forge-s2650
cargo clippy -p forge-s2650 --all-targets -- -D warnings
```

- `tests/cpu.rs`: reset state, 13-bit page wrapping across fetch/relative/indirect/indexing,
  register bank switching (`PSL.RS`), all load/store/ALU/logic/compare/rotate instructions,
  exhaustive 2-digit BCD addition and subtraction with `DAR`, status word instructions with live
  `Sense` input and `Flag` output pins, all branch/subroutine/return instructions (`BCTR`, `BCTA`,
  `BCFR`, `BCFA`, `BRNR`, `BRNA`, `BIRR`, `BIRA`, `BDRR`, `BDRA`, `BSTR`, `BSTA`, `BSFR`, `BSFA`,
  `BSNR`, `BSNA`, `BXA`, `BSXA`, `ZBRR`, `ZBSR`, `RETC`, `RETE`), 8-level `RAS` wraparound,
  non-extended and extended I/O, `HALT` and direct/indirect vectored interrupts, `Cpu::run` vs
  `Cpu::step` equivalence, and monotonic cycle timestamps across all 256 opcodes.
- `tests/state.rs`: `forge-state` savestate roundtrip determinism, damaged state rejection and
  safety, and section layout hash pinning.
