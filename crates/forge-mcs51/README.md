# forge-mcs51

The Intel MCS-51 microcontroller family (`8031`, `8051`, `8751`, `8052`) and Dallas's DS5002FP
secure microprocessor, exact to each machine
cycle, for any machine that has one. It is our own clean-room implementation written from public
Intel documentation, under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *MCS-51 Microcontroller Family User's Manual* (Intel publication 272383) | Intel Corporation | Manufacturer technical manual; facts taken | All 255 defined opcodes and reserved `0xA5`, machine-cycle counts (1/2/4 cycles, 12 osc clocks per cycle), direct vs indirect addressing above `$7F`, bit-addressable RAM and SFRs, 4 register banks, `PSW` flags and parity, `DA A`, `MUL AB`, `DIV AB`, quasi-bidirectional port latch vs pin reads, Timers 0 and 1 (modes 0 to 3), 8052 Timer 2 (capture, auto-reload, baud-rate generator), and the 2-level priority interrupt controller (`IE`/`IP`/`TCON`/`SCON`) |
| *Secure Microcontroller User's Guide* and the DS5002FP data sheet | Dallas Semiconductor | Manufacturer technical manuals; facts taken as remembered, not copied | `ds5002`: `MCON`, `RPCTL`, timed access, the partition and range of the byte-wide bus, the random number generator, and the watchdog. The programs of eight Gaelco games run on it as they do in MAME 0.289 |

## What it does not use

No other emulator's source code (MAME, FBNeo, Raine, or any third-party MCS-51 core in any language
or HDL) was read or consulted.

## Tests

```sh
cargo test -p forge-mcs51
cargo clippy -p forge-mcs51 --all-targets -- -D warnings
```

- `tests/cpu.rs`: all 256 opcode encodings (all 255 valid instructions plus reserved `0xA5`), exact
  machine-cycle counts (1, 2, and 4 cycles), 8051 128B vs 8052 256B internal RAM direct/indirect
  access, bit-addressable RAM and SFRs, 4 register banks, exhaustive `DA A` / `ADD` / `ADDC` /
  `SUBB` / `MUL AB` / `DIV AB` flags, `MOVC`/`MOVX`, port latch vs pin reads on read-modify-write
  instructions, Timers 0 and 1 (modes 0 to 3), 8052 Timer 2 (capture, auto-reload, baud-rate
  generator), 2-level priority interrupts with `RETI` and one-instruction inhibit after `IE`/`IP`,
  and `Cpu::run` equivalence against `Cpu::step`.
- `tests/ds5002.rs`: the DS5002FP's memory map, timed access, watchdog and state.
- `tests/state.rs`: `forge-state` savestate roundtrip determinism, damaged-state validation, and
  `8051` v1 section layout hash pinning.
