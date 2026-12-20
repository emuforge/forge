# forge-i386

The Intel 386 (80386DX) processor, for any machine that has one: the whole instruction set in its
16 and 32-bit forms, real mode, and protected mode with segments, gates, privilege levels
and exceptions.

It is our own implementation, written from public documents, under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *80386 Programmer's Reference Manual* (1986) | Intel | public document; facts taken | encodings, operations, flags, clock counts, descriptors, gates, exceptions |
| *386 DX Microprocessor* data sheet | Intel | public document; facts taken | the state after reset |
| An x86 processor, watched | this project | measured | results and flags of 3,000,000 random instructions (`AAA`, `AAS`: the adjustment carries from `AL` into `AH`) |

## What it does not use

No other emulator's source, of an x86 processor in any language or form. No machine's BIOS or
ROM bytes.

## How it works

- `Cpu::run(bus, until)` runs to a cycle count. The board's `Bus` sees 8, 16 and 32-bit
  little-endian reads and writes (which may be unaligned), instruction bytes and I/O ports.
- `Cpu::set_irq` drives `INTR` between runs; `Bus::acknowledge_irq` gives the vector. `Cpu::nmi`
  latches an NMI.
- Instructions in memory that the board declares constant (`Bus::code_is_constant`) are decoded
  once, into a table of 16,384 entries by linear address. Others are decoded each time.
- `CF`, `OF` and `AF` are kept as the carries of the last operation, and `ZF`, `SF` and `PF` as
  its result: an operation stores words, and a condition reads bits of them.
- Clocks are the manual's, for aligned memory without wait states: the early-out multiplier, the
  bits that `BSF` and `BSR` pass over, one clock for an address of two registers, and the
  "m" of a branch, the components of the instruction it goes to. The prefetch queue is not
  modelled.
- A faulting instruction leaves registers and memory as they were and can run again.
- A repeated string instruction that reaches the end of a run stops between two elements and
  goes on in the next.
- Savestates: section `I386` version 1 (`forge-state`). Nothing derived is saved.

Not emulated: paging, hardware task switches and virtual 8086 mode (an attempt stops the
processor, which `Cpu::shut_down` reports), debug register breakpoints, and the 387. Without a
coprocessor an `ESC` instruction does nothing, or raises exception 7 when `CR0` says so.

## Wait loops

`Cpu::run` passes a loop that only waits for an interrupt at once, with the same registers, memory
and cycles at the end of every run as running it (`src/spin.rs` says how it is proved). A board
opts in with `Bus::read_is_pure` and `Bus::write_is_plain`, which name its ROM and the RAM that
nothing else writes during a run. `Cpu::set_idle_skip(false)` runs every instruction.

## Tests

```sh
cargo test -p forge-i386
```

The manual's definitions: flags of every byte pair, conditions, rotates, addresses, clocks, reset,
interrupts in both modes and across privilege levels, call gates, faults, strings cut by runs, and
savestates; and wait loops run with and without the skip and compared after every run.

On an x86 Linux host with `nasm` and `ld`, the same instructions can be run on the host's own
processor, in 32-bit mode, and compared:

```sh
cd crates/forge-i386/examples
nasm -f elf32 host.asm -o /tmp/host.o && ld -m elf_i386 /tmp/host.o -o /tmp/host
cargo run --release -p forge-i386 --example host_compare -- /tmp/host 1000000 1
```

The last two arguments are how many instructions and the seed. Flags that the manual leaves
undefined are not compared.
