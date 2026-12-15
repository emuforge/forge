# forge-i8080

The Intel 8080 microprocessor, exact to each bus cycle, for any machine that has one. It is our own
implementation written from scratch from public Intel documentation, under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *Intel 8080 Microcomputer Systems User's Manual* (September 1975) | Intel Corporation | Manufacturer technical manual; facts taken | All 244 documented opcodes, machine cycles, T-state counts, flag definitions, `DAA` algorithm, `ANA`/`ANI` auxiliary carry behavior, two's-complement subtraction `AC` semantics, `HLT`, `EI`/`DI`, `RESET`, and `INTA` interrupt sequences |
| *Intel 8080 Assembly Language Programming Manual* (1975) | Intel Corporation | Manufacturer programming manual; facts taken | Instruction encoding, register pair conventions, condition bit behavior, and stack layout |
| Publicly documented Intel 8080A opcode decoding behavior | Public hardware documentation | Facts taken | Undocumented opcode aliases (`0x08`/`0x10`/`0x18`/`0x20`/`0x28`/`0x30`/`0x38` as `NOP`, `0xCB` as `JMP`, `0xD9` as `RET`, `0xDD`/`0xED`/`0xFD` as `CALL`) |

## What it does not use

No other emulator's source code (MAME, FBNeo, or any third-party 8080 core in any language or HDL)
was read or consulted.

## Tests

```sh
cargo test -p forge-i8080
cargo clippy -p forge-i8080 --all-targets
CHIP_TESTS=FOLDER \
  cargo test --release -p forge-i8080 --test cpm_diag -- --nocapture
```

- `tests/cpu.rs`: all 256 opcodes (including undocumented aliases), exact cycle counts (including
  taken vs untaken conditional `CALL`/`RET`/`JMP`), `IN`/`OUT` port accesses, `EI` one-instruction
  delay, `DI`, `HLT` and halted cycle skipping, `Bus::int`/`Bus::acknowledge`, direct `Cpu::rst`
  and `Cpu::interrupt` injection (including Space Invaders mid-screen `RST 1` and vblank `RST 2`),
  `RESET`, and `Cpu::run` equivalence against `Cpu::step`.
- `tests/alu.rs`: exhaustive ALU flag verification across all 8-bit inputs (`ADD`, `ADC`, `SUB`,
  `SBB`, `CMP`, `ANA`, `XRA`, `ORA`, `INR`, `DCR`, `DAD`, rotates, `STC`/`CMC`/`CMA`) and all
  1,024 `(A, AC, CY)` input combinations of `DAA`.
- `tests/state.rs`: `forge-state` savestate roundtrip determinism, damaged state rejection/safety,
  and section layout hash pinning.
- `tests/cpm_diag.rs`: runs the public-domain CP/M 8080 diagnostic ROMs (`TST8080.COM`,
  `8080PRE.COM`, `CPUTEST.COM`, `8080EXM.COM`) from `$CHIP_TESTS` when set; skips cleanly when
  unset.
