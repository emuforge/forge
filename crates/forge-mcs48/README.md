# forge-mcs48

The Intel MCS-48 family (8048, 8049, 8050, and the 8035/8039/8040 without ROM), exact to each machine
cycle, for any machine that has one: the Odyssey² and Videopac (odemu) among others. With it is an
assembler, so that a console's own program written by us is source in its repository and built
without outside tools.

- **The processor** (`Cpu`): every instruction with its cycles, both register banks, the 8-level stack
  in RAM, the timer and the event counter on `T1`, the external and timer interrupts, the memory bank
  bit for JMP and CALL, the ports and the bus. The machine is a `Bus`: program memory, the external
  memory of `MOVX`, the ports, `T0`/`T1` and the interrupt pin, each with the cycle at which the
  processor touches it. `program_data` is the read of program memory as data (`MOVP`, `MOVP3`,
  `JMPP`'s table), apart from instruction fetches, so that a machine can watch what a game reads of a
  console's own ROM.
- **The assembler** (`asm::assemble`, and the `mcs48-asm` command): Intel's mnemonics, labels and
  local labels (`.name`), `org`, `db`, `equ`, `low()` and `high()`, and expressions. It says which
  bytes a source writes, so that a build can fill the rest and refuse a routine that runs into
  another. `mcs48-asm SOURCE OUT [FROM TO]` writes a binary for test programs.
- **Savestates** through `forge-state`.

## Sources

Written from Intel's MCS-48 Family User's Manual as the author knows it, and checked with tests
(`tests/cpu.rs`) for each kind of instruction, the timer and counter, the interrupts and the memory
bank. odemu's test programs, run against MAME as a closed box, check it in a machine. No other
emulator's source was read.
