# forge-tms9918

Texas Instruments' TMS9918A video display processor, and its PAL sibling the TMS9929A, drawn
lazily and exact to the dot. It knows no console: sgemu (SG-1000, SC-3000) uses it. It is our own
implementation, written from public documents, under MPL-2.0. How the chip works, as this crate needs
it, is in [sgemu's `docs/hw/vdp.md`](https://github.com/emuforge/sgemu/blob/main/docs/hw/vdp.md).

## What it rests on

| Source | Author | Link | Terms | Used for |
|---|---|---|---|---|
| TMS9918A/TMS9928A/TMS9929A Video Display Processors Data Manual (November 1982) | Texas Instruments | read from the scan at <https://git.applefritter.com/Apple-1-Tools/apple1-videocard-lib/raw/branch/main/docs/TMS9918A_TMS9928A_TMS9929A_Video_Display_Processors_Data_Manual_Nov82.pdf> | the maker's public data manual; facts taken, no text or table copied | the ports and their byte pairs, the address register and read-ahead, registers 0 to 7, the four modes and their tables (table 3-2), sprites, the status register and its flags, `/INT`, the access delays (table 2-2, section 5.4), the line and frame lengths (table 3-3, section 3.6), Y, R-Y and B-Y of each colour (table 2-3) |
| SPPA004A, "TMS9928/29 and TMS9128/29 Interface to Color Monitors" | Texas Instruments | in Karl Guttag's archive below | the maker's application report; facts taken | the formula from Y, R-Y and B-Y to RGB: the VDP's R-Y is divided by 1.14 and its B-Y by 2.03, and G = (Y - 0.30 R - 0.11 B) / 0.59 |
| "9918 address select / RAM data load timing" (1978) | Sergio Maggi, from Karl Guttag's documents | <http://spatula-city.org/~im14u2c/vdp-99xx/> (Joe Zbiciak's page of what Karl Guttag sent him) | no licence stated; facts taken | the horizontal counter, and which memory slot of a line does what: names, colours, patterns, sprites' vertical positions, the four sprites' six reads, the CPU's slots, refresh, the blanking and sync |
| "Pattern and sprite processing" (1978) and "Super Pattern Graphics Mode" | Karl Guttag | same page | no licence stated; facts taken | the order of the reads and the colour latch; the sprite search, its range test against the line before, the stop at a fifth sprite, the six reads and the pattern addresses; Graphics II's tables shortened by the base registers' low bits |
| TMS9918A, almost complete description including undocumented features, v0.4.2 (2002) | Sean Young, with notes by Tursi and Charles MacDonald | SMS Power!'s Development documents, `tms9918a.txt` | no licence stated; facts taken | the read-ahead and the one address register, the control pair's reset by other accesses, the AND masks of Graphics II, the undocumented modes, the fifth sprite number without a fifth sprite, register bits that are not used |
| Sega SC-3000H hardware notes (2004) and Sega Master System VDP documentation (2002) | Charles MacDonald | SMS Power!'s Development documents page (he asks that they are credited, not re-hosted and not linked directly) | facts taken | the 4/16K bit's address order (measured on a TMS9929A), unused register bits, a data write filling the read-ahead byte, the PAL SC-3000H's crystal driving its TMS9929A, and the PAL border split (measured on a Master System's VDP) |

## What it does not use

No other emulator's source, of these consoles or of a TMS9918 in any language or form, HDL too.
Sean Young's colour table is taken from an emulator and is not used: `palette()` computes the
colours from TI's table and TI's formula. openMSX's VRAM timing articles were not read (they
measure the V9938, and say that their TMS9918 part is reconstructed). No leaked documents, no
console ROM or BIOS. No public test ROM for the TMS9918 itself with a licence was found.

## Tests

```sh
cargo test -p forge-tms9918
```

- `tests/modes.rs`: each mode, the undocumented ones too, from small setups of memory.
- `tests/sprites.rs`: where sprites show, their sizes, four on a line, the end of the list,
  coincidence and the status that they leave.
- `tests/ports.rs`: the control pair, the address, the read-ahead byte, register bits and the 4K
  address order.
- `tests/timing.rs`: frame lengths, the frame flag and `/INT` to the dot, writes in the middle of a
  line, and drawing late against drawing dot by dot over random accesses (pictures, reads and the
  saved state at the same moment).
- `src/draw.rs` (`span_tests`): spans of every length against one dot at a time, in each mode, with
  random memory and sprites, over two frames (pictures and saved state).
- `tests/state.rs`: savestates in the middle of a line and at a frame's end, their layout, and the
  palette.

The copies of the documents that were read are kept, not committed, in `tms9918-docs/` of the
folder that `CHIP_TESTS` names. No test needs them.
