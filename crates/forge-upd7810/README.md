# forge-upd7810

NEC's uPD7810 and uPD78C10 8-bit single-chip microcomputers (and the uPD7811 and uPD78C11, which
are the same with a mask ROM the board can put in the address space), written from scratch under
MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *uPD7810/7811 User's Manual* and data sheets | NEC Corporation | Manufacturer's manuals; facts taken, in our own words | Instruction set with states and skip conditions, the repeated `MVI A`, `MVI L` and `LXI H` rule, register sets, special registers, timers, the timer/event counter, serial interface, A/D converter, interrupt sources, priorities and vectors |
| *uPD78C10/78C11 data sheet* | NEC Corporation | As above | `STOP`, `ZCM`, the CMOS part's mode registers |

The manuals were not at hand as files while the crate was written: it was written from what is
known of them. That is why the instruction set was checked from outside against a running MAME:
random programs ran on both, and the registers, flags and states after each instruction were
compared, with MAME's debugger naming the instructions. What differs is below.

## What it does not use

No emulator's source for this family was read: not MAME's, nor any other.

## Choices

- **Half carry** takes the carry in into account in `ADC`, `ACI`, `SBB` and the like, as the
  manual defines the flag. MAME leaves it out.
- **`DAA`** adds 6 to the low digit whenever `HC` is set, as NEC's table has it. MAME does nothing
  in one of those rows.
- **Interrupts** take 16 states to enter, as `SOFTI` does. MAME counts none.
- **Opcodes that are not assigned** do nothing and take their fetch time.
- **An asynchronous character** is received whole (`Cpu::serial_receive`); in the I/O interface
  mode the bits are clocked one by one, the top one first.

## What is missing

- The counter output pins `CO0` and `CO1`.
- `STOP` is `HLT`: the oscillator does not stop, and its start-up time is not counted.
- Zero-crossing detection (`ZCM` is only kept).
- Wait states, and the pins `ALE`, `RD`, `WR` and `M1`.

## Speed

The peripherals are worked out from the state count when something can see them. A short loop that
only waits is passed whole iterations at a time (`src/spin.rs`) in memory that the board declares
pure (`Bus::read_is_pure`), with the same state at the end of each run.

## Tests

```sh
cargo test -p forge-upd7810
cargo clippy -p forge-upd7810 --all-targets -- -D warnings
```

`src/tests.rs` covers flags, skips and the time a skipped instruction takes, `DAA` for every sum of
two packed decimals, `MUL`, `DIV`, `BLOCK`, `TABLE`, calls, both register sets, ports, interrupts
and their priorities, the timers, the event counter, the A/D converter, the serial interface, waits
passed at once against stepped ones, and the savestate's layout.
