# forge-m6809

Motorola MC6809 / MC68A09 8-bit microprocessor core, written from scratch from public Motorola data sheets, under MPL-2.0. Lifted from `emuforge/vexemu` (`vex-m6809`) so every emuforge emulator that uses a 6809 can share it.

- **Cycle-level bus interface (`Bus`)** where every `read`, `fetch`, and `write` represents one E-clock cycle and internal CPU dead cycles call `idle`.
- **Full Page 1, Page 2 (`$10`), and Page 3 (`$11`) instruction sets**, indexed addressing postbytes, `DAA`, `MUL`, `SEX`, `EXG`/`TFR`, `CWAI`/`SYNC`, `SWI`/`SWI2`/`SWI3`, and `IRQ`/`FIRQ`/`NMI` (including post-reset NMI arming on first load of `S`).
- **Safe Rust (`#![forbid(unsafe_code)]`)**, zero per-step heap allocations, and deterministic savestates via `forge-state`.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *MC6809 / MC6809E 8-Bit Microprocessing Unit Data Sheet* | Motorola Semiconductor Products Inc. | public datasheet; facts taken | Bus timing, pin/interrupt behavior, cycle counts |
| *MC6809-MC6809E Microprocessor Programming Manual* (M6809PM) | Motorola Semiconductor Products Inc. | public documentation; facts taken | Register set, instruction encodings, indexed postbytes, condition codes, interrupts |

## What it does not use

No other emulator's source code or 6809 CPU core in any language or form, and no HDL/FPGA cores.

## Wait loops

A board that steps the CPU asks `Cpu::branched_back` after each step and, when it holds, calls
`Cpu::pass_wait` with the cycles it would still step before anything outside can change
(`src/spin.rs`). The loop from the branch's target is run once for real on a bus that watches it.
It is a wait when every address it reads or fetches is one for which the board's
`Bus::read_is_pure` holds, it writes nothing, no interrupt is due, and it comes back to its start
with every register as it was but for the cycle count; an inner loop that comes back to the same
start up to 32 instructions before the state repeats is part of one iteration. Whole iterations
are then counted as cycles up to the limit; the board steps the rest. Fewer than 64 cycles are
always stepped. `read_is_pure` is `false` by
default, and a board that opts in promises that those reads change nothing in the board and that
it sets the interrupt lines only between its steps in answer to writes, or outside the cycles it
gives. A loop found not to be a wait is looked at again after 1,024 more branches back to it.
`cargo test -p forge-m6809` runs a poll, an interrupt that ends it and a counted loop against the
same program stepped.
