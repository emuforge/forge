# forge-arm26

The ARM2 and ARM3 processors, whose `R15` holds a 26-bit program counter together with the
flags, interrupt masks and mode. Acorn's Archimedes and Data East's 32-bit arcade boards (chips
101 and 156) have one.

- **The whole ARM2 instruction set** and the ARM3's `SWP`, with the four modes and their banked
  registers, and what `R15` reads as in each place an instruction can name it.
- **Cycle counts of the data sheets**, by sequential, non-sequential and internal cycles, each as
  many clocks as the board says (`Timing`).
- **Loops that only wait are passed** by whole turns, with the same registers, memory and cycle
  count as running them, where the board says which reads have no effect (`Bus::read_is_pure`).
- **Safe Rust** (`#![forbid(unsafe_code)]`), generic over `Bus`, versioned savestates through
  `forge-state`.

Written from Acorn's and VLSI's public documents: the VL86C010 (ARM2) RISC family data manual,
the VL86C020 (ARM3) data sheet, and the ARM60 and ARM610 data sheets for the 26-bit
configuration.

Not emulated: the address exception (a data address keeps its 32 bits, and the board decodes what
it decodes) and coprocessors, whose instructions trap as undefined.
