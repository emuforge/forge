# forge-v30

NEC V20, V30, V33, V25, V35 and V30MZ core under MPL-2.0, written from NEC's and Intel's public
manuals; the V20/V30/V33 clocks and prefetch queue follow MAME's BSD-3-Clause `nec` timing (see
`src/lib.rs` and `src/nec_timing.rs`).

## Wait loops

`V30::run` passes wait loops at once (`src/spin.rs`). When a jump goes back less than 64 bytes,
the loop from its target is run once for real on a bus that watches it. It is a wait when every
address it reads or fetches is one for which the board's `Bus::read_is_pure` holds, it writes
nothing, does no I/O, port, DMA, hold, `REP` or coprocessor access, takes no interrupt, and
comes back to its start with the processor exactly as it was: registers, flags, prefetch queue,
and on the V25/V35 the internal RAM, SFRs and timers, but for the cycle count and the timers'
deferred cycles. An inner loop that comes back to the same start up to 32 instructions before
the state repeats is part of one iteration. Whole iterations are then counted as cycles up to
the end of the run and, on the V25/V35, short of the next timer event; the rest of the run is
stepped, so cycles, registers and memory are what stepping every instruction leaves.

`read_is_pure` is `false` by default: nothing is skipped until a board opts in, by address
range, for ROM and for RAM that nothing else writes during the CPU's run. Opting in also
promises that the board changes no interrupt, NMI, DMA or hold input within a run while the CPU
only reads such addresses. A loop found not to be a wait is looked at again after 1,024 more
jumps back to it (eight loops are remembered); this cache is derived, never saved, and does not
change what the CPU does.

## Tests

`cargo test -p forge-v30` runs each wait form against the same program stepped on a bus that
declares nothing pure: a poll left when memory changes between runs, a poll left by an
interrupt, a wait with an inner loop, a counted loop and a writing loop (both stepped), and a
V35 whose timer interrupts the wait at the same cycle as stepping.
