# forge-tms9900

TI's TMS9900 family of 16-bit processors on 8-bit buses: the TMS9980A and the TMS9995. Their sixteen
registers are in RAM, where the workspace pointer says. It is from scratch, MPL-2.0.

A machine implements `Bus` and calls `Cpu::run`. The bus has bytes, the single bits of the
communications register unit, and the level of the interrupt that is asked for.

## What it rests on

| Source | Used for |
|---|---|
| TI, *TMS 9900 Microprocessor*, *TMS 9980A/TMS 9981* and *TMS 9995* data manuals | the instructions, the status bits, the numbers of cycles, the interrupts |
| MAME 0.289, run and not read | what the numbers of cycles are compared with |

## Limits

- The manuals' facts are as the author knew them; no copy was at hand. Two programs, of about 85,000
  instructions, ran the same as in MAME, which covers the instructions that they use. `DIV`, `DIVS`,
  `MPYS`, `XOP` and `STCR` were not compared.
- The TMS9995's bytes are read and written when an instruction runs, not a cycle early as by its
  prefetch.
- Its decrementer and its internal flags are there; the interrupt of an arithmetic overflow is not.
- `IDLE` waits for an interrupt. `CKON`, `CKOF`, `LREX` and `RSET` reach the machine by
  `Bus::external`.
