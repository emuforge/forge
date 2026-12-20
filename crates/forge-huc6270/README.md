# forge-huc6270

Hudson Soft's HuC6270 video display controller and HuC6260 video colour encoder: VRAM and its DMA,
the sprite table, raster and vertical blank interrupts, background and sprite lines, and the
colour table with its dot clocks.

It is pcemu's own implementation, written from public documentation (MPL-2.0); pcemu's
`ATTRIBUTION.md` lists what it rests on, chiefly Charles MacDonald's *PC Engine Technical
Documentation*. The VRAM's size is the machine's: 32K words on the PC Engine, 64K words on Data
East's Battle Rangers board.
