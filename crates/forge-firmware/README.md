# forge-firmware

Watches a console's own program (a BIOS, a boot ROM, a chip's firmware) where it meets the game, so
that our own replacement can be written from what it is seen to do, and never from its code. The
harness's [firmware guide](https://github.com/emuforge/harness/blob/main/guides/firmware.md) has the
rules.

- **The original runs the game,** from a dump of the developer's own console. At each call from the
  game into it, the machine is copied and the copy runs the same call with ours, from the same state.
  Registers, where the call returns to, the memories that the emulator names, and the time are
  compared.
- **What matters to the game:** for the first calls of each address that differ, the original's state
  after the call gets only our registers, then our followed memories too, and both go on for a while
  with the time the same.
- **What is never shown:** no instruction inside the original is logged; a value that the call could
  have taken from the original's own bytes shows as `rom`; a call that reads many of them is told only
  as where and how much it wrote; the stack below the game's is not compared.

## Using it

An emulator implements `Watched` for its console in its developer program, behind a Cargo feature
called `firmware` that is off by default and in no published build, and calls `compare`:

```rust
#[cfg(feature = "firmware")]
let report = forge_firmware::compare(&mut machine, &input, &forge_firmware::Options::default());
print!("{}", report.text());
```

`identify` names a dump by its SHA-1 from the emulator's list of known good dumps. The report's last
line is JSON, which forge's `tools/firmware.py` sums over a list of games, ranking the routines by
how many games ours changes. cvemu's `cvemu-dev compare` is the first user.
