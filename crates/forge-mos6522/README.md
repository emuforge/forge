# forge-mos6522

The MOS Technology 6522 Versatile Interface Adapter: two ports of eight lines with their handshake
lines, two timers and a shift register. It is written from MOS Technology's data sheet.

A machine runs it with `tick`, tells it what its input lines are, and looks at its output lines and its
interrupt. With emulators in forge it is used by arcade boards with a 6502 or a 6809.
