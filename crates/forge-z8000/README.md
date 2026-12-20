# forge-z8000

The Zilog Z8002 (the Z8000 without segments), written from scratch. It knows no machine: a board
implements `Bus` and runs `Cpu::run(bus, until)` in the processor's own cycles.

What it rests on, and what is left out, is in the crate's documentation (`src/lib.rs`).

- `execute.rs`: decoding and the instructions
- `alu.rs`: arithmetic, shifts and flags
- `block.rs`: block moves, comparisons, translation and I/O
- `spin.rs`: loops that only wait are passed by whole turns, with the same cycles
- `state.rs`: the savestate (`Z800`, version 1)
