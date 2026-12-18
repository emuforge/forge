# forge-sh2

The Hitachi SH-2 (SH7604) 32-bit processor, for any machine that has one: the whole SH-2
instruction set with its delay slots, and the SH7604's on-chip 4 KiB cache RAM, interrupt
controller, free-running timer, watchdog timer, divider and two-channel DMA controller.

It is our own implementation, written from public documents, under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *SH-1/SH-2 Programming Manual* | Hitachi | public document; facts taken | instruction encodings, operations, cycle counts, delay slots and exceptions |
| *SH7604 Hardware Manual* | Hitachi | public document; facts taken | the on-chip peripherals, interrupt priorities and vectors |

## What it does not use

No other emulator's source, of an SH processor in any language or form. No machine's BIOS or
ROM bytes.

## How it works

- `Sh2::run(bus, until)` runs to a cycle count; the run loop is not inlined into the board.
  The board's `Bus` sees 8, 16 and 32-bit big-endian reads and writes and instruction fetches;
  on-chip registers and the cache RAM never reach it.
- Each opcode has a fixed cycle count, and the bus adds no wait cycles. The timers count
  lazily and are brought up to date when read and at their next event.
- An interrupt can become pending only after a data read or write, an `SR` write, an on-chip
  register access, or between runs, and the run loop looks again only after those. It is
  never taken in a delay slot.
- Savestates: section `SH2\0` version 1 (`forge-state`). Nothing derived is saved.

## Idle loops

Most of what an arcade SH-2 runs is a loop that waits for the next interrupt: a counter in RAM
and a poll of a flag that the interrupt sets (Psikyo), a poll of a word (Kaneko), or a round of
idle tasks with interrupts masked and unmasked (Capcom CPS-3). `Sh2::run` skips whole periods of
such a loop, on every host, WebAssembly too, with the same result as running it (`src/spin.rs`
says how it is proved).

- A board opts in with `Bus::plain`, which names its RAM and ROM: memory that reads have no
  effect on, and that nothing but this CPU changes during a run. The default is none, which
  runs every instruction.
- A loop is tried when a backward branch goes to the same place twice in a row. Its period is
  run once on a copy of the CPU, through a bus that keeps writes to itself; the proof is kept
  and checked again (registers, code, memory) before each later skip.
- A skip never passes the run's end or the next timer event, and leaves one period for the
  interpreter, so registers, memory and cycles at the end of every run are the interpreter's.
- `Sh2::set_idle_skip(false)` runs every instruction, for comparisons.

## Tests

```sh
cargo test -p forge-sh2
```

Instruction sequences with their results from the manuals; savestates; and for idle loops, the
same programs run with and without the skip and compared after every run (state, memory and
cycles): a counter loop, a poll with a delay slot, a task loop with `SR` changes and a call, a
counter compared with a limit, and 400 random loops.
