# forge-tlcs90

Toshiba TLCS-90 (`TMP90840` / `TMP90841` / `TMP90844`) 8-bit CPU and integrated microcontroller
core, written clean-room from public Toshiba technical manuals under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *Toshiba TLCS-90 Family User's Manual* | Toshiba Corporation | Manufacturer technical manual; facts taken | Complete TLCS-90 ISA, primary opcodes and `0xE0..=0xFF` source/destination/register prefix decoding, addressing modes (including signed `(HL+A)` and `$+2+d16` relative base for `JRL`/`CALR`/`LDAR`), flag semantics (`S Z I H X V N C`), `MUL`/`DIV`, block transfers/searches, `INCX`/`DECX`, `TSET`, interrupt stacking (`PC` + `AF`) and `RETI`, and state timings |
| *TMP90840 / TMP90841 / TMP90844 Data Sheet* | Toshiba Corporation | Manufacturer datasheet; facts taken | Internal memory map (`0xFEC0..=0xFFBF` 256-byte RAM, `0xFFC0..=0xFFFF` SFRs), 4x 8-bit timers (`T0..T3` with 16-bit cascade and `phiT1`/`phiT4`/`phiT16` prescaler), 16-bit timer `T4` (`TREG4`/`TREG5`/`CAP1`/`CAP2`/`T4MOD`/`T4FFCR`), watchdog timer (`WDMOD`/`WDCR`), interrupt controller (`INTEH`/`INTEL`/`IRFH`/`IRFL`, vectors `0x0010..=0x0080`), I/O ports `P0..P8`, bank registers `BX`/`BY`, serial interface, and A/D converter registers |

## What it does not use

No other emulator's source code (MAME, FBNeo, mdemu, or any third-party TLCS-90 core in any
language) was read or consulted.

## Tests

```sh
cargo test -p forge-tlcs90 --offline
cargo clippy -p forge-tlcs90 --all-targets --offline -- -D warnings
```
