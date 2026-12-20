# forge-eeprom

Serial EEPROMs, the chips that many cartridges keep their saves in. They know no console: a board
gives each the levels of the lines it drives after each change, and reads back the one the chip
drives. No published emulator uses them yet: a rewrite of nesemu from scratch, which is not published, was made with them. They are our own implementations, written from the makers' data sheets
under MPL-2.0.

| Module | Chips | Bus |
|---|---|---|
| `i2c` | the 24C02 (256 bytes, a device byte and a word address, 8-byte pages) and Xicor's X24C01 (128 bytes, the word address in the first byte, 4-byte pages) | two wires, SCL and SDA |
| `microwire` | the 93C66, 512 bytes in its x8 organisation (ORG low) | CS, CLK, DI and DO |
| `microwire16` | the 93C46, 64 words of 16 bits (ORG high) | CS, CLK, DI and DO |

## What it rests on

| Source | Author | Used for |
|---|---|---|
| AT24C01D/AT24C02D data sheet (document 8871F) | Atmel (Microchip) | the 24C02: start and stop, the device byte, acknowledges, page writes, current and random reads |
| X24C01 data sheet | Xicor | the X24C01: its word address with R/W in one byte, its 4-byte pages |
| 93AA66A/B/C, 93LC66A/B/C, 93C66A/B/C data sheet (DS21795E) | Microchip | the 93C66: the start bit, opcodes and addresses for x8, READ with its dummy 0 and sequential reads, EWEN and EWDS, WRITE, ERASE, ERAL and WRAL |
| 93AA46A/B/C, 93LC46A/B/C, 93C46A/B/C data sheet (DS21749) | Microchip | the 93C46: the same instructions with six address bits and words of 16 bits, and the programming time |

Each rule names the section it rests on. **Writes are done at once**, where the chips take a few
milliseconds, and the chip answers "ready" at once. `microwire16` can also stay busy for a time that the
board gives (`with_programming_time`, `advance`), for programs that wait to see it busy. What a board reads on a line that no chip drives
is the board's to say.
