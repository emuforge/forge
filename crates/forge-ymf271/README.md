# forge-ymf271

Yamaha's YMF271-F (OPX), the FM and sample chip of Seibu's SPI and Jaleco's MegaSystem 32 boards:
48 slots in 12 groups, each slot an FM operator or a voice that plays external memory. It is our own
implementation, under MPL-2.0, and knows no board.

## What it rests on

| Source | Used for |
|---|---|
| Yamaha, *YMF271-F (OPX)* data sheet, as it is generally known: no copy was open while this was written | the registers, the sync modes, the waveforms, the level and time scales |
| MAME 0.289's chip, run as a closed box: registers written from a script on a real board's memory map, and its output recorded sample by sample | every number that the table below lists |

Nobody here has measured a real chip. Where the two sources may differ from one, so does this crate.

### Measured values

| What | Value |
|---|---|
| Envelope times | to 0.01 ms, rates 4 to 63; the last rates are not halvings |
| Key scale | adds to the rate up to 31 |
| Total level | 0.75 dB a step |
| Channel levels | 0, 2.5, 6, 8.5, 12, 14.5, 18.1, 20.6, 24.1, 26.6, 30.1, 32.6, 36.1 dB, then silent |
| Feedback | 0, 16, 32, 64, 128, 256, 512, 1024 of the output's units |
| Modulation depth | from the modulated slot's feedback field |
| Pitch depth of the LFO | 0 to 79.3 cents for `PMS` 0 to 7 |
| LFO period | a multiple of 128 samples |
| Sample voices | `fns` is 1 to 2 times the rate that `fs` selects (44,100 Hz, halved up to three times), `block` the octave |
| Loop | a voice that passes its end address goes back by the end less the loop address |

### Where it goes its own way

| MAME 0.289 | This crate |
|---|---|
| rounds every LFO frequency to a multiple of 0.673 Hz | has each of the 256 settings |
| stops a whole FM voice when slot 1's envelope ends | lets each slot go on to its own end |
| `AMS` 1 makes a slot 1.49 times as loud while the LFO is at its top, where the other depths attenuate: the factor is 1 plus what is missing to a full attenuation, as a 32-bit product that overflows gives it. With a slow LFO it stays so | attenuates by 5.9 dB there |

Not played, and not in MAME either: detune, `AccOn`, and the alternating loop.

## How it works

- A board counts samples with `tick`, which moves the timers, and has them made in runs: `sync`
  before a register access and `drain` at the end of a frame.
- A slot that is silent costs nothing, and a run of samples keeps one slot's state in registers.
- `write_memory` hands a write to external memory back to the board, for flash or RAM behind the chip.
- Savestates: section `Y271` version 2 (`forge-state`). Version 1 loads.

## Tests

```sh
cargo test -p forge-ymf271
```

Levels, times, pitch, wiring, timers, memory access and savestates, none of which needs a game.
