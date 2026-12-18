# forge-scsi

SCSI targets as a board's SCSI controller (the initiator) sees them: a phase at a time and a byte
at a time. It knows no controller chip and no console. Our own implementation under MPL-2.0,
from the public SCSI-2 standard (ANSI X3.131-1994).

- `Target`: what any target is to a controller.
- `cdrom::CdRom`: a SCSI-2 CD-ROM drive over a `forge-disc` `Disc` (CUE/BIN, ISO or CHD).

## How a controller drives a target

The bus is modelled at the level of information transfer, not single signals, so a controller
chip (an MB89352, a WD33C93, a 5380 ...) is written over this trait and needs nothing else:

| Bus event | Call |
|---|---|
| SELECTION, with or without ATN | `select(atn) -> bool` (false: no answer, a selection timeout) |
| MSG, C/D, I/O lines | `phase()`, `Phase::signals()` (bit 2 MSG, bit 1 C/D, bit 0 I/O), `Phase::is_in()` |
| REQ | `req()`: the target offers a byte (IN phases) or wants one (OUT phases) |
| data lines in an IN phase | `data()`, the byte before it is taken |
| REQ/ACK handshake, IN | `read_byte()`; OUT: `write_byte(byte)`. Each may change the phase |
| a DMA engine or FIFO | `read_bytes(&mut [u8])`, `write_bytes(&[u8])`: as many as the phase has |
| ATN, RST | `set_atn(bool)`, `bus_reset()` |
| time | `advance(ticks)`, `busy_ticks()` (REQ stays off while the target works) |

A command is: `select`, COMMAND (the CDB's bytes), then DATA IN or DATA OUT if the command has
data, STATUS (one byte), MESSAGE IN (COMMAND COMPLETE), and BUS FREE. A controller compares
`phase()` with the phase it expects, as the chips do for a "phase mismatch". Selection with ATN
goes to MESSAGE OUT (IDENTIFY, ABORT, BUS DEVICE RESET, NO OPERATION; others are answered with
MESSAGE REJECT); releasing ATN goes on to COMMAND. These targets never disconnect, so no
reselection is needed.

```rust
use forge_scsi::{Phase, Target, cdrom::CdRom};

let disc = forge_disc::Disc::from_chd(source)?;   // a reader the front end opened
let mut cd = CdRom::new(Some(disc));
cd.select(false);
cd.write_bytes(&[0x28, 0, 0, 0, 0, 16, 0, 0, 1, 0]); // READ(10): LBA 16, one block
let mut block = [0u8; 2048];
cd.read_bytes(&mut block);                            // DATA IN
let status = cd.read_byte();                          // STATUS: 00h GOOD
let message = cd.read_byte();                         // MESSAGE IN: 00h COMMAND COMPLETE
assert_eq!(cd.phase(), Phase::BusFree);
```

## The CD-ROM drive

TEST UNIT READY, REZERO UNIT, REQUEST SENSE, READ(6), READ(10), READ(12), SEEK, INQUIRY,
MODE SELECT/SENSE (6 and 10: block descriptor, pages 01h, 0Dh, 0Eh), RESERVE, RELEASE,
START STOP UNIT, SEND DIAGNOSTIC, PREVENT ALLOW MEDIUM REMOVAL, READ CAPACITY, VERIFY,
READ TOC (formats 0 and 1, LBA or MSF), READ HEADER, READ SUB-CHANNEL, and the CD audio commands
(PLAY AUDIO 10/12/MSF/TRACK INDEX, PAUSE/RESUME, STOP PLAY), with audio rendered as 44,100 Hz
stereo samples by `CdRom::render`. Other commands get CHECK CONDITION, ILLEGAL REQUEST.

- Logical blocks are 2,048 bytes; MODE SELECT can set 512, 1,024 or 2,352 (raw sectors).
- After power on and a bus reset, the first command gets UNIT ATTENTION (power on or reset), as
  drives do (`with_unit_attention(false)` turns it off). Without a disc: NOT READY, medium not
  present.
- INQUIRY says vendor `FORGE`, product `CD-ROM`; `set_inquiry` gives a board the names its game
  checks.
- Savestate: section `SCCD`, version 1. The disc is not in it.
- `Timing::INSTANT` (the default) answers at once; `Timing { command }` holds REQ off for that
  many of the board's ticks after a command's last byte.

The tests include a real CD's CHD when `FORGE_TEST_CD_CHD` names one: every data sector read by
READ(10) through the drive is the disc's.
