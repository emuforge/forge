# forge-i960

The Intel 80960KA, written from scratch. It knows no machine: a board implements `Bus` and runs
`Cpu::run(bus, until)` in the processor's own cycles, and sets its four interrupt pins.

What it rests on, and what is left out, is in the crate's documentation (`src/lib.rs`).

- `lib.rs`: the registers, calls and returns, interrupts and the run loop
- `execute.rs`: decoding and the instructions
- `state.rs`: the savestate (`I960`, version 1)
