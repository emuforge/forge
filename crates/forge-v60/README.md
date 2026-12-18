# forge-v60

NEC V60 and V70 core under MPL-2.0, written from the public *NEC V60/V70 Microprocessor User's
Manual* (see `src/lib.rs`).

## Wait loops

`V60::run` passes wait loops at once (`src/spin.rs`); a board that steps the CPU itself calls
`V60::branched_back` after each step and, when it holds, `V60::pass_wait` with the cycles it
lets the CPU run before anything outside can change (the end of its slice, the next timer
event). The loop from the branch's target is run once for real on a bus that watches it. It is
a wait when every address it reads or fetches is one for which the board's `Bus::read_is_pure`
holds, it writes nothing, does no I/O and takes no interrupt, and it comes back to its start
with every register, `PSW` and privileged register as it was, but for the cycle count. An inner
loop that comes back to the same start up to 32 instructions before the state repeats is part
of one iteration. Whole iterations are then counted as cycles up to the limit; the rest is
stepped.

`read_is_pure` is `false` by default: nothing is skipped until a board opts in, by address
range, for ROM and for RAM (or a status word) that nothing changes during the CPU's run.
Opting in also promises that the interrupt inputs do not change within the run while the CPU
only reads such addresses. A loop found not to be a wait is looked at again after 1,024 more
branches back to it; this cache is derived, never saved, and does not change what the CPU does.

## Tests

`cargo test -p forge-v60` runs a poll left when memory changes and when an interrupt comes, a
counted loop, and `pass_wait` driven step by step, each against the same program stepped on a
bus that declares nothing pure.
