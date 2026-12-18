# forge-6502

The MOS 6502, exact to each bus cycle, for any machine that has one: the NMOS 6502 with its decimal
mode, and the Ricoh 2A03's version without it (the NES's). It knows no console. No published emulator
uses it yet: a rewrite of nesemu from scratch, which is not published, was made with it. It is our own implementation, written from public documents and checked with
public tests, under MPL-2.0. Its `src/lib.rs` says how it works and what each rule rests on.

**Every call to `Bus::read` or `Bus::write` is one cycle,** dummy reads and writes included, and the
processor samples `Bus::nmi` and `Bus::irq` after each. DMA that holds the processor up (RDY) is done
inside a read. A machine can also skip loops that only wait (`Cpu::waiting`, `wait.rs`), with a
check that the result is the same. A machine that steps the processor instruction by
instruction asks `Cpu::branched_back` after each step and, when it holds, calls `Cpu::pass_wait`
with the cycles it would still step and a `peek` for the reads it promises (RAM and ROM that
nothing else writes meanwhile): it counts the whole passes of a wait that fit, none when fewer
than 64 cycles are left. A loop found not to wait is looked at again after 1,024 more jumps back
to it.

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| NESdev Wiki: "CPU interrupts", "CPU power up state", "Status flags", "CPU unofficial opcodes", "Programming with unofficial opcodes" | its contributors | <https://www.nesdev.org/wiki/> | none stated; facts taken | interrupts and their hijacking, power on and reset, the flags, the unofficial instructions and their unstable constants |
| *Documentation for the NMOS 65xx/85xx Instruction Set* ("64doc"), revision 1.8 (1994) | John West and Marko Mäkelä | `6502_cpu.txt` on nesdev.org | none stated; facts taken | the bus cycles of every addressing mode, the unofficial instructions, decimal mode |
| *Decimal Mode*, appendix A | Bruce Clark | 6502.org tutorials | none stated; facts taken | the result and flags of `ADC` and `SBC` in decimal mode on the NMOS 6502 |
| SingleStepTests 65x02, `nes6502/v1` | Thomas Harte and others | <https://github.com/SingleStepTests/65x02>, commit `2f6980a2d95757486c7bee24355c360e40e2a224` | MIT | every opcode on the 2A03, 10,000 cases each, with every bus cycle; the constant of `ANE` and the bus while jammed. Read from `$CHIP_TESTS/65x02`, not in the repository |
| `instr_test-v5` | blargg | the nes-test-roms collection | none stated; run only | the constant of `LXA` on the 2A03, from checksums made on an NES |

SingleStepTests' set was made by an implementation, not measured; where hardware evidence differs,
that decides (`tests/single_step.rs` names the case).

## What it does not use

No other emulator's source, of any console or of a 6502 in any language or form, HDL and
transistor-level simulations (Visual 6502, Visual 2A03) too.

## Limits

`src/lib.rs` lists them: `SHA`, `SHX`, `SHY` and `TAS` do not see DMA in their fourth cycle, and the
unstable constants of `ANE` and `LXA` are the ones named there.

## Tests

```sh
cargo test -p forge-6502                                  # everything that needs no download
CHIP_TESTS=FOLDER \
  cargo test --release -p forge-6502 --test single_step   # SingleStepTests, 1.1 GB of JSON
```
