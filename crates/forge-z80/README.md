# forge-z80

The Zilog Z80, exact to each bus cycle, for any machine that has one. It knows no console: sgemu
(SG-1000, SC-3000) and msemu (Master System, Game Gear) use it. It is our own implementation, written
from public documents and checked with public tests, under MPL-2.0. How the chip works, as this crate
needs it, is in [sgemu's `docs/hw/z80.md`](https://github.com/emuforge/sgemu/blob/main/docs/hw/z80.md).

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| Z80 CPU User Manual (UM0080) | Zilog | <https://www.zilog.com/docs/z80/um0080.pdf>, read from the SMS Power! mirror `uploads/Development/z80cpu_um.zip` | the maker's free manual; facts taken | every documented instruction, its machine cycles and T-states; the opcode fetch, memory, I/O and interrupt acknowledge cycles with their automatic waits; IM 0, 1 and 2; NMI; HALT; `LD A,I` and an interrupt |
| The Undocumented Z80 Documented, v0.91 (2005-09-18) | Sean Young | SMS Power! mirror `uploads/Development/z80-documented.pdf` | GNU FDL 1.1 or later; facts taken, no text copied | undocumented opcodes (SLL, IXH/IXL/IYH/IYL, the `ED` copies, `DDCB`/`FDCB` with a register), flags 3 and 5, `BIT`, block instructions and their flags (found by Ramsoft), DAA (tables found by Stefano Donati), the interrupt flip-flops, prefixes and interrupts, the R register, power on and reset |
| Z80Decoder wiki, pages "Undocumented Flags" and "NMI during EI Anomaly" | David Banks (hoglet67) | <https://github.com/hoglet67/Z80Decoder/wiki> | no licence stated; facts taken | flags of an interrupted (repeating) block instruction; Q and `SCF`/`CCF` on Zilog NMOS parts (found by Patrik Rak, 2012); a `DD` or `FD` before `SCF`/`CCF` zeroes Q (found by Tony Brewer); NMI right after `EI` |
| z80test 1.2a | Patrik Rak | <https://github.com/raxoft/z80test> | MIT | z80full, z80doc, z80flags, z80docflags, z80ccf and z80memptr, recorded on a Zilog Z80 in a 48K Spectrum. Their `.tap` files are in `tests/data/z80test/` with the licence beside them |
| SingleStepTests z80, v1 | SingleStepTests | <https://github.com/SingleStepTests/z80>, commit `ebe1875d48f374bcfd4b505d8eb8ee751568b5f7` | MIT | every opcode with its prefixes, 1,000 cases each: registers with MEMPTR and Q, memory, ports and every bus cycle. Read from `$CHIP_TESTS/z80`, not in the repository. Only its README, licence and `v1` data were fetched |

SingleStepTests' README says that the set was made by translating another emulator's Z80, so it
checks consistency and is not a measurement. The manual, Young and z80test decide where they
disagree with it. This crate passes all of them, so they agree wherever they test the same thing.

The MEMPTR document by boo_boo, Vladimir Kladov and Martin Korth (cpcwiki) is where MEMPTR's rules
were first written down. Its site refused to be read here, so the rules in this crate are the
values that SingleStepTests show, checked on hardware by z80memptr. Young (4.1) names MEMPTR's
part in `BIT n,(HL)`.

## What it does not use

No other emulator's source, of these consoles or of a Z80 in any language or form, HDL too:
of any project only the README, licence and file names may be read. SingleStepTests'
`generation/` folder, which is such code, was not fetched. No FUSE test files (they sit in an
emulator's source tree). No leaked documents, no console ROM or BIOS, no Spectrum ROM: z80test runs
on a small machine of our own that gives it its two ROM routines.

## Tests

```sh
cargo test -p forge-z80                                  # everything that needs no download
CHIP_TESTS=FOLDER \
  cargo test --release -p forge-z80 --test single_step   # SingleStepTests, 1.6 GB of JSON
cargo test --release -p forge-z80 --test z80test -- --nocapture   # what z80test prints
```

- `tests/single_step.rs`: all 1,604 files of SingleStepTests, 1,604,000 cases. Without
  `CHIP_TESTS` it says so and passes.
- `tests/z80test.rs`: the six z80test programs, each with 156 tests passed and the 4 for NEC's
  and ST's `SCF`/`CCF` skipped, as on a Zilog Z80.
- `tests/cpu.rs`: reset, interrupts in each mode, NMI (from a button, and falls of the pin that the bus reports), `EI`'s delay, `HALT`, a halted CPU's skip
  against running every NOP, prefixes, wait states and the T-state of each access.
- `tests/state.rs`: savestates, and the layout of their section.

ZEXDOC and ZEXALL for the Master System (GPL-2.0, fetched, not committed) run on the whole machine,
in sgemu's `crates/sgemu-core/tests/zexall.rs` and msemu's `crates/msemu-core/tests/zexall.rs`: all
79 CRCs of each are the ones recorded on a Master System (`docs/development.md`, "Test programs").
