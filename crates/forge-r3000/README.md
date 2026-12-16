# forge-r3000

The MIPS R3000A processor (MIPS I instruction set, COP0 system control coprocessor, and 4 KiB direct-mapped
instruction cache), for any machine that has one. It knows no console: it moves out of `emuforge/ps1emu`
(`ps1-r3000`, MPL-2.0) so both PlayStation and PlayStation 2 (IOP) cores share one processor implementation.

It is our own implementation, written from public documents and checked with public tests, under MPL-2.0.

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| MIPS I / R3000A architecture manuals | MIPS Technologies | public documents | facts taken | MIPS I instruction encoding, branch and load delay slots, signed/unsigned arithmetic, `LWL`/`LWR`/`SWL`/`SWR`, `MULT`/`DIV`, COP0 exception model |
| psx-spx (`stable` commit `6d7d1bc106a7e0b616b0330fe58401ab1ba57f0f`) | Martin Korth and maintainers | none granted (see `ps1emu`'s `ATTRIBUTION.md` caveat) | facts only; no text or code copied | COP0 register map (`PRId`, `SR` write mask, `Cause`, `DCIC`), `0xFFFE_0130` cache control, isolated cache access, multiply/divide timing |
| SingleStepTests/r3000 (`v1`, commit `51e227447d0b93882a8f13c87c6cee72819efdd3`) | its authors | <https://github.com/SingleStepTests/r3000> | MIT | one-instruction consistency checks (read from `$R3000_TESTS`, `$CHIP_TESTS/r3000/v1`, or `$PS1_R3000_TESTS`; never committed; generated data, never proof) |

## What it does not use

No other emulator's source, of any console or of an R3000A in any language or form, HDL too. No leaked or
confidential documents, and no console BIOS or ROM bytes.

## Tests

```sh
cargo test -p forge-r3000
CHIP_TESTS=FOLDER cargo test --release -p forge-r3000 --test single_step
```
