# forge-m37710

Mitsubishi M37710 and M37702 core under MPL-2.0, written from the public *7700 Series Software
Manual* and *M37710/M37702 Group User's Manual* (see `src/lib.rs`).

## Wait loops

`M37710::run` passes wait loops at once (`src/spin.rs`). When a branch goes back less than 64
bytes, the loop from its target is run once for real on a bus that watches it. It is a wait when
every external address it reads or fetches is one for which the board's `Bus::read_is_pure`
holds, it writes nothing outside the chip, reads no port or A/D input, takes no interrupt, and
comes back to its start with every register, the internal RAM and the SFRs as they were, but
for the cycle count and the timers' deferred cycles. Internal RAM polls need nothing from the
board but a pure program ROM. An inner loop that comes back to the same start up to 32
instructions before the state repeats is part of one iteration. Whole iterations are then
counted as cycles up to the end of the run and short of the next timer event; the rest is
stepped.

`read_is_pure` is `false` by default: nothing is skipped until a board opts in, by address
range, for ROM and for RAM that nothing else writes during the CPU's run. Opting in also
promises that the interrupt inputs change only between runs. A loop found not to be a wait is
looked at again after 1,024 more branches back to it; this cache is derived, never saved, and
does not change what the CPU does.

## Tests

`cargo test -p forge-m37710` runs an internal RAM poll, an external poll left when the board
writes, and a counted loop against the same program stepped on a bus that declares nothing pure.
