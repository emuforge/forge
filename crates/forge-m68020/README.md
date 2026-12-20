# forge-m68020

Motorola MC68020 and MC68EC020 core under MPL-2.0, written from Motorola's public
*M68000 Family Programmer's Reference Manual* and *MC68020 User's Manual* (see `src/lib.rs`).

## Wait loops

`Cpu::run` passes wait loops at once (`src/spin.rs`). When a branch goes back less than 64
bytes, the loop from its target is run once for real on a bus that watches it. It is a wait when:

- every address it reads or fetches is one for which the board's `Bus::read_is_pure` holds;
- every write goes to an address for which `Bus::write_is_plain` holds and stores the value
  already there (a watchdog kick into RAM, the same return address pushed again), except at
  most one counter: an `ADDQ`, `SUBQ`, `ADDI` or `SUBI` to memory whose address no other
  access of the loop reads but, at most, one `CMPI` of the same size;
- it takes no interrupt or other exception, and comes back to its start with every register as
  it was, but for the cycle count and the cached time of the next interrupt check.

An inner loop that comes back to the same start up to 32 instructions before the state repeats
is part of one iteration. Whole iterations are then counted as cycles up to the end of the run
and the next interrupt check. A counter is stepped by the same number of iterations, and only
as far as its instruction's flags stay what they were in the watched iteration: no carry,
overflow, sign change or zero. With a `CMPI`, it also stops short of every value from the
watched iteration's on that would change that comparison's flags: the immediate, and the
immediate plus half the range. The rest of the run is stepped, so cycles, registers and memory
are what stepping every instruction leaves.

Both bus methods are `false` by default: nothing is skipped until a board opts in, by address
range, for ROM and for RAM that nothing else writes during the CPU's run. Opting in also
promises that `Bus::ipl` changes only at `Bus::next_interrupt` or after a write that
`Bus::write_may_affect_ipl` flags, and that the wait cycles of those addresses do not depend on
the time. A loop found not to be a wait is looked at again after 1,024 more branches back to
it; this cache is derived, never saved, and does not change what the CPU does.

## Tests

`cargo test -p forge-m68020` runs each form against the same program stepped on a bus that
declares nothing pure: a poll left when memory changes and when an interrupt comes, a loop that
stores the same value each pass, an idle counter cut short at its sign boundary, a counter that
another instruction reads, a counter compared with a limit and passed up to it, the same near
the sign boundary, a counter that ends its loop at zero, and a counted loop.
