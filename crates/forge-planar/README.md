# forge-planar

Many consoles keep a row of a tile as bit planes: one byte for each bit of the
colour number, with the leftmost dot in bit 7. The TMS9918A's patterns are one
plane (with a colour for 1 and one for 0), the Master System's and the Game Gear's
tiles are four, and the NES's, the Game Boy's and the SNES's two, four or eight.

An emulator that takes each dot's bits one at a time pays for it in every dot of
every line. This crate gives the colour numbers of all 8 dots at once, as the 8
bytes of a `u64` with the leftmost dot in the lowest byte, from a table of 256
entries (`SPREAD`): each plane is one look-up and a shift, and the planes are
ORed together. A row of one plane with two colours is one multiply and an XOR.

- `spread(byte)`: the 8 bits of a byte, each in a byte of its own.
- `planes2`, `planes4`: the colour numbers of 2 or 4 planes.
- `two_colours(pattern, c0, c1)`: `c1` where the pattern has a 1, `c0` where it
  has a 0.

Take a byte out with `(dots >> (8 * x)) as u8`, or write all 8 with
`dots.to_le_bytes()`.

It is our own, and has no sources but arithmetic. Its tests compare every result
with taking each bit alone, for every byte of each plane.

forge-tms9918 and msemu's Master System VDP use it.

## License

MPL-2.0, as all of forge.
