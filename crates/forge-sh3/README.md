# forge-sh3

The Hitachi SH-3 (SH7709S) 32-bit processor, for any machine that has one: the instruction set
without DSP, the register banks and exceptions, the 16 KiB cache as a timing model, and the
on-chip interrupt controller, timers, DMA controller and I/O ports.

It is our own implementation, written from public documents, under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *SH-3/SH-3E/SH3-DSP Programming Manual* | Hitachi | public document; facts taken | instruction encodings, operations, cycle counts, delay slots and exceptions |
| *SH7709S Hardware Manual* | Hitachi | public document; facts taken | cache, bus state controller, interrupts, timers, DMA, ports |

## What it does not use

No other emulator's source, of an SH processor in any language or form. MAME running games was
traced from outside, to compare instructions.

## How it works

- Code is decoded once into blocks: straight-line code up to an unconditional branch. A delay slot
  is placed before its branch, so nothing has to be remembered between the two. A write to
  memory that a block came from throws the blocks away, and a block that writes over its own
  code ends there. `NOP`s are only counted, and a comparison joins the branch on it.
- Cycles are counted by the block. Interrupts are taken between blocks, so `Sh3::run` may pass
  its end by one block's length (at most 48 instructions).
- The cache keeps tags only, and memory is always up to date. One compare answers an access to the
  line last used in its set; everything else goes through `Cache::access`. What the bus takes follows
  the registers as the program sets them (`WCR1`, `WCR2`, `BCR2`, `MCR`, `FRQCR`). A read waits for the
  bus; a write-back and a write past the cache go on after their instruction and keep the bus busy.
- A register is waited for one cycle after a load, and a product as long as the multiplier takes.
- The board gives main RAM as a slice (`Bus::ram`), and everything else goes through `Bus::read` and
  `Bus::write`.

Not emulated: address translation (`LDTLB` does nothing), address errors (a misaligned access uses
the aligned address), DMA requests other than auto-request, and the serial ports, real-time
clock, A/D converter and user break controller, whose registers only hold what is written.

## Loops that only wait

`Sh3::run` skips whole turns of a loop that waits for an interrupt, a flag, a timer, a DMA channel
or a board register, with the same registers, memory and cycles as running them
(`src/spin.rs` says how it is proved). A board says with `Bus::stable_until` how long a
register keeps its value. `Sh3::set_idle_skip(false)` runs every instruction, for comparisons.

## Savestates

Section `SH3\0` version 1 (`forge-state`). Nothing derived is saved.
