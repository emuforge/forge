# forge-ata

An ATA (IDE) hard disk as the board it is cabled to sees it: the task file registers, the commands
a game's code gives a hard disk, PIO transfers through the 16-bit data register, DMA transfers for
a board with a DMA engine, and the interrupt line (INTRQ, gated by nIEN). It knows no console. Our
own implementation under MPL-2.0, from the public ATA standards.

The disk's sectors come from an `Image`: `forge-disc`'s `HardDisk` (a hard disk's CHD) or a
`MemoryImage`. **The image is never written.** What the game writes is kept by the drive in
memory, over the image, and in its savestate (section `ATA `, version 1), so the player's file
stays as it is. `AtaDrive::written` and `AtaDrive::restore_written` let a board keep those sectors
between sessions, as it would NVRAM.

## Commands

| Command | Codes |
|---|---|
| READ SECTORS, READ MULTIPLE, READ DMA | 20h/21h, C4h, C8h/C9h |
| WRITE SECTORS, WRITE MULTIPLE, WRITE DMA | 30h/31h, C5h, CAh/CBh |
| READ VERIFY SECTORS | 40h/41h |
| IDENTIFY DEVICE | ECh |
| SET FEATURES (transfer mode, write cache, look-ahead, defaults, retries, ECC bytes) | EFh |
| SET MULTIPLE MODE (powers of two up to 16, 0 for off) | C6h |
| INITIALIZE DEVICE PARAMETERS | 91h |
| RECALIBRATE, SEEK | 1xh, 7xh |
| EXECUTE DEVICE DIAGNOSTIC | 90h |
| READ BUFFER, WRITE BUFFER | E4h, E8h |
| CHECK POWER MODE, IDLE, STANDBY, SLEEP, FLUSH CACHE | E0h to E7h, 94h to 99h |

Any other command is aborted (ABRT). Addresses are 28-bit LBA or CHS, with the geometry that
INITIALIZE DEVICE PARAMETERS set. A software reset (SRST) and the hardware reset end with the
drive's signature in the registers. IDENTIFY DEVICE sends the CHD's own data when it has some
(`IDNT` metadata), else an ATA-4 drive's of the image's geometry. A board sets the words its games check with
`set_identify` (and `put_text` for the serial, firmware and model strings); the words that
commands change (current geometry, multiple setting, transfer mode) stay the drive's.

## Time

The drive counts time in the board's own ticks (`Timing`: a command's overhead, each sector, a
reset). The board calls `advance` as its clock runs, and `busy_ticks` says when the drive will
next change. `Timing::INSTANT`, the default, does every step at once, so BSY is never seen.

## A board's side

```rust
use forge_ata::{AtaDrive, reg};

let disk = forge_disc::HardDisk::from_chd(source)?;   // a reader the front end opened
let mut drive = AtaDrive::new(Some(Box::new(disk)), 0);
drive.write(reg::SECTOR_COUNT, 1);
drive.write(reg::DEVICE_HEAD, 0xE0);                    // LBA, device 0
drive.write(reg::STATUS_COMMAND, 0x20);                 // READ SECTORS
let word = drive.read_data();
let interrupt = drive.irq();
```

Register reads and writes go to `read`/`write` (Command Block, CS0 addresses 1 to 7),
`read_data`/`write_data` (and their 32-bit forms, two words at a time), `read_alt_status` and
`write_control` (Control Block). Two drives on one cable are both written to, and only the one
the Device/Head register selects answers and runs commands.

## What it rests on

| Source | Author | Used for |
|---|---|---|
| *AT Attachment Interface for Disk Drives* (ANSI X3.221-1994, ATA-1) | ASC X3T10 | the task file, CHS addressing, RECALIBRATE, the command protocols |
| *AT Attachment Interface with Extensions* (ANSI X3.279-1996, ATA-2) | ASC X3T10 | LBA, READ/WRITE MULTIPLE, SET MULTIPLE MODE, SET FEATURES, IDENTIFY DEVICE's words |
| *AT Attachment with Packet Interface Extension* (ANSI NCITS 317-1998, ATA/ATAPI-4) | NCITS T13 | IDENTIFY DEVICE's words 53 to 88, the power commands, FLUSH CACHE, DMA protocols |

Performance: the data register's read and write are a check and a copy; a whole block is read from
the image when the drive offers it, and the hot paths keep block ends in a cold function.
