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
