# forge-m6805

The Motorola HMOS M6805 / MC68705P3 / MC68705R3 / MC68705U3 8-bit single-chip microcontroller
family, written from scratch from public Motorola technical manuals under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *M6805 HMOS / M146805 CMOS Family Microcomputer / Microprocessor User's Manual* (M6805UM) | Motorola Semiconductor Products Inc. | Manufacturer technical manual; facts taken | Complete HMOS instruction set, addressing modes (including 9-bit `IX1`), exact HMOS machine cycle counts, `CC` flag semantics (`111H_INZC`), `BRSET`/`BRCLR` carry behavior, interrupt priority and 5-byte stack frame layout, `RTI`/`RTS`/`SWI`, internal I/O port and DDR semantics, and 8-bit decrementing timer with 7-bit prescaler |
| *MC6805P2 / MC68705P3 / MC68705R3 / MC68705U3 Technical Data Sheets* | Motorola Semiconductor Products Inc. | Manufacturer datasheets; facts taken | Variant memory maps (11-bit vs 12-bit address space, 64-byte vs 112-byte RAM, 5-bit vs 6-bit stack window), 4-bit vs 8-bit Port C, input-only Port D, `TDR`/`TCR` register definitions, `MISC` (`INT2`), `PCR`, `ACR`/`ARR`, and vector tables (`$07F8-$07FF` / `$0FF8-$0FFF`) |

## What it does not use

No other emulator's source code (MAME, FBNeo, Raine, or any third-party 6805 core in any language
or HDL) was read or consulted.

## Tests

```sh
cargo test -p forge-m6805
cargo clippy -p forge-m6805 --all-targets -- -D warnings
```

- `tests/cpu.rs`: all 256 opcodes, exact HMOS cycle counts, all addressing modes (including 9-bit
  non-wrapping `IX1`), flag behavior (`H`, `N`, `Z`, `C` across `ADD`/`ADC`/`SUB`/`SBC`/`CMP`/`CPX`,
  logical, load/store, RMW, `BRSET`/`BRCLR`), all 16 branches including `BIL`/`BIH`, `SWI`/`INT`/`TIMER`/
  `INT2` stack frames and priority, stack wrapping on P2 vs P3/R3/U3, Ports A-D + DDRs, `TDR`/`TCR`
  prescaler and clocking modes, `ACR`/`ARR`, and `Cpu::run` equivalence against `Cpu::step`.
- `tests/state.rs`: `forge-state` savestate roundtrip determinism across all 4 models, damaged-state
  rejection and safety, and section layout hash pinning.
