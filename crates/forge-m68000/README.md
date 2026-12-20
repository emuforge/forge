# forge-m68000

Motorola 68000 and 68010 CPU core, written from public Motorola documentation and checked against public tests, under MPL-2.0. Lifted from `emuforge/ngemu` (`ng-m68000`) so every emuforge emulator that uses a 68000 can share it.

- **24-bit bus interface (`Bus`)** passing CPU cycle timestamps for lazy peripheral catch-up and interrupt priority caching (`next_interrupt`).
- **Full MC68000 instruction set**, supervisor/user stacks, exception frames (including 7-word Address Error frames), trace mode, BCD ops (`ABCD`/`SBCD`/`NBCD`), and invariant wait-loop fast-forwarding.
- **MC68010 (`Cpu::new_68010`)**: `VBR`, `MOVEC`, `MOVES`, `RTD`, `MOVE` from `CCR`, stack frames with a format word, its own execution times, and loop mode.
- **Safe Rust (`#![forbid(unsafe_code)]`)**, zero per-step heap allocations, and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *M68000 Family Programmer's Reference Manual* (M68000PM/AD) | Motorola | public documentation; facts taken | Instruction encodings, addressing modes, condition codes, privilege model |
| *MC68000 8-/16-/32-Bit Microprocessors User's Manual* (MC68000UM/AD) | Motorola | public documentation; facts taken | Section 8 execution times and exception stack frames; section 9 and appendix A for the MC68010's times and loop mode |
| SingleStepTests `m68000` | Thomas Harte and contributors | MIT | Edge-case flag behavior on `ABCD`, `SBCD`, `NBCD`, `DIVU`/`DIVS` overflow, and `CHK` |
| YACHT (Yet Another Cycle Hunting Table) | Jorge Cwik | public document; facts taken | `BCHG`/`BSET`/`BCLR` on a data register by bit number |
| "68000 division timing" | Jorge Cwik | public document; facts taken | `DIVU`/`DIVS` cycles by operand |
| MAME 0.289 `m68000` (`vpa_sync`, its microcode, and traces of it) | Olivier Galibert | BSD-3-Clause; facts taken, no code | The E-clock wait of an autovector and where an instruction latches the interrupt level |

## What it does not use

No other emulator's source code or 68000 CPU core in any language or form beyond the timing facts above, and no HDL/FPGA cores.
