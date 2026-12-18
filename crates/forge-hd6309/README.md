# forge-hd6309

Hitachi HD6309 and Konami `052001` core under MPL-2.0, written from the public HD6309 technical
reference and the MC6809 programming manual (see `src/lib.rs`).

## Wait loops

A board that steps the CPU asks `Cpu::branched_back` after each step and, when it holds, calls
`Cpu::pass_wait` with the cycles it would still step before anything outside can change
(`src/spin.rs`). The loop from the branch's target is run once for real on a bus that watches it.
It is a wait when every address it reads or fetches (opcode fetches too) is one for which the
board's `Bus::read_is_pure` holds, it writes nothing and drives no `SETLINE`, no interrupt is due,
and it comes back to its start with every register as it was; an inner loop that comes back to
the same start up to 32 instructions before the state repeats is part of one iteration. Whole
iterations are then counted as cycles up to the limit; the board steps the rest. Fewer than 64
cycles are always stepped. `read_is_pure`
is `false` by default, and a board that opts in promises that those reads change nothing in the
board and that it sets the interrupt lines only between its steps in answer to writes, or outside
the cycles it gives. A loop found not to be a wait is looked at again after 1,024 more branches
back to it. `cargo test -p forge-hd6309` runs a poll, an interrupt that ends it and a counted loop
against the same program stepped.
