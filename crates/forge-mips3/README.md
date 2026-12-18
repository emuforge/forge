# forge-mips3

The MIPS III 64-bit processor as the IDT R4600 and R4700 (Orion) implement it, for any machine
that has one: the integer unit, the COP0 system control coprocessor (exceptions, interrupts, the
Count/Compare timer, the 48-pair joint TLB), and the COP1 floating-point unit. Either byte order.

It is our own implementation, written from public documents, under MPL-2.0.

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| *IDT79R4600 and IDT79R4700 RISC Processor Hardware User's Manual*, revision 2.0, April 1995 | Integrated Device Technology | bitsavers, `components/idt/risc/1995_IDT_79R4600_4700_Hardware_Users_Manual_Rev_2.pdf` | public document; facts taken | instruction encodings and operations (appendices A and B), CP0 registers and exceptions (chapters 4 and 5), the FPU (chapter 6), `WAIT` and standby (appendix D), multiply/divide timing (table 2.2), FPU latencies (tables 1.19 and 6.14), the R4600/R4700 differences from the R4000 (tables 1.22 to 1.25) |

## What it does not use

No other emulator's source, of a MIPS processor in any language or form, HDL too. No leaked or
confidential documents, and no machine's BIOS or ROM bytes.

## How it works

- `Mips3::run(bus, until)` runs to a cycle count; the run loop is not inlined into the board.
  Exceptions, interrupts, `WAIT`, the timer and full address translation are cold paths.
- The board's `Bus` sees physical addresses in the CPU's byte order (8 to 64-bit reads and
  writes, an instruction fetch, and wait cycles it may report per instruction). kseg0 and
  kseg1 in kernel mode translate without leaving the hot path.
- Interrupt pins: `set_irq_line(n, level)` drives `Int[n]` (Cause `IP[n+2]`); the timer is
  `IP7`. Interrupts are taken between instructions, not on a delay slot.
- The hot loop compares the cycle count with one limit per instruction; the timer, a pending
  interrupt, `WAIT` and a spin loop to look at each lower that limit.
- Spin loops: a short straight loop that only reads COP0 `Cause`/`Status`, computes from them
  and from registers it does not write, and counts (`ADDIU`/`DADDIU rx, rx, imm` read by
  nothing else), runs many iterations at once once its branch was taken twice in a row. Its
  counters and the cycle count come out as running each instruction would leave them, and it
  never runs past the run's end or the timer. A pin change or an exception forgets the loop.

## Timing

One pipeline cycle per instruction. `MFHI`/`MFLO` wait for a multiply or divide (table 2.2).
FPU operations cost their latency (table 6.14) when they issue. Count ticks every two pipeline
cycles. Taking an interrupt costs a cycle. `WAIT` stops until an interrupt pin or the timer is
asserted. The caches are not modelled (`CACHE` is a no-op), nor are load-use and branch
interlocks.

## Limits

- Physical addresses are 32 bits (the R4600 has 36): TLB frames above 4 GiB fold.
- The `RE` (reverse user endianness) bit is kept but does not reverse.
- Denormal operands and results are computed as IEEE 754 says (or flushed with `FS`), where
  the R4600 would take an unimplemented-operation exception for software to finish them.
- 64-bit instructions run in user and supervisor mode without `UX`/`SX`.

## Tests

```sh
cargo test -p forge-mips3
```

The tests are instruction sequences with their results as the manual gives them: delay slots
and branch-likely, jumps and links, sign extension, 64-bit shifts, multiply and divide with the
`HI`/`LO` interlock, overflow and address errors, `LWL`/`LWR`/`LDL`/`LDR`/`SWL`/`SWR` in both
byte orders, `LL`/`SC`, Count/Compare, interrupts and `ERET`, `WAIT`, spin loops (counted exactly, left when
a pin rises, and not skipped when the delay slot changes the condition), TLB mapping, invalid
pages and refills, the FPU's arithmetic, conversions in each rounding mode, compares and
`FR=0` register pairs, and savestates.
