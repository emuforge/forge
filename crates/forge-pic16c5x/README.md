# forge-pic16c5x

Microchip PIC16C54 / PIC16C55 / PIC16C56 / PIC16C57 / PIC16C58 12-bit baseline RISC
microcontroller family core, written from scratch from the Microchip PIC16C5X Datasheet (DS30453)
under MPL-2.0.

## What it rests on

| Source | Author | Terms | Used for |
|---|---|---|---|
| *PIC16C5X EPROM/ROM-Based 8-Bit CMOS Microcontroller Series Data Sheet* (DS30453) | Microchip Technology Inc. | Manufacturer datasheet; facts taken | Complete 33-instruction 12-bit baseline ISA (Table 8-2), instruction cycle timing, `STATUS` (`PA2:PA0`, `/TO`, `/PD`, `Z`, `DC`, `C`), 2-level hardware call stack, `CALL`/`GOTO`/`PCL` paging and bit-8 clearing, `FSR`/`INDF` indirect addressing and 4-bank RAM organization (`PIC16C57`/`PIC16C58`), `PORTA`/`PORTB`/`PORTC` with `TRIS` masks and RMW pin sampling, `TMR0` + shared 8-bit prescaler + 2-cycle write inhibit + `T0CKI` edge clocking, `OPTION`, `WDT`, `CLRWDT`, `SLEEP`, and reset vector / reset condition tables (Tables 7-1 and 7-2) |

## What it does not use

No other emulator's source code (MAME, FBNeo, mdemu, or any third-party PIC16C5X core in any
language or HDL) was read or consulted.

## Tests

```sh
cargo test -p forge-pic16c5x
cargo clippy -p forge-pic16c5x --all-targets -- -D warnings
```

- `tests/cpu.rs`: all 5 variants (`Pic16c54`, `Pic16c55`, `Pic16c56`, `Pic16c57`, `Pic16c58`), all
  33 instructions, exact cycle counts, `ADDWF`/`SUBWF` carry and digit-carry (not-borrow) corner
  cases, `RRF`/`RLF` carry rotation, `BCF`/`BSF`/`BTFSC`/`BTFSS`/`DECFSZ`/`INCFSZ` skipping,
  2-level stack overflow/underflow, `PA1:PA0` paging for `GOTO`/`CALL`/`PCL`, computed jump tables,
  `STATUS` read-only `/TO` and `/PD`, `FSR`/`INDF` banked RAM and self-reference, `PORTA`/`PORTB`/
  `PORTC` with `TRIS` masks and RMW, `TMR0` internal/external clocking, prescaler rates up to
  1:256, 2-cycle write inhibit, `WDT`/`CLRWDT`/`SLEEP`/wake-up resets, and `Cpu::run` equivalence.
- `tests/state.rs`: `forge-state` savestate roundtrip and post-load execution equivalence across
  all 5 variants, layout probe pinning, and rejection of corrupted savestate invariants.
