# Building on an emuforge core: start here

This is for a person or an agent who builds a front end, a tool or a test on emuforge's cores,
and has not seen their code. The specification is
[cores and front ends](https://github.com/emuforge/harness/blob/main/guides/frontends.md#the-session-and-its-control)
in the harness. Nothing here needs a game: the test core takes any `.test` file.

## Choose a way in

| You want to | Use | Start from |
|---|---|---|
| step a core yourself, from C or any language with a C FFI | the C API, `include/emuforge.h` | `examples/step.c` |
| step a core yourself, from Rust | forge-app's `library::Library` | `../forge-testcore/examples/step.rs` |
| control a game that a person plays, from a script | `--control`, a Unix socket with a line of JSON for each call | `socat - UNIX-CONNECT:PATH`, then `{"call": "hello"}` |
| launch a core as a program and drive it | `--core`, the same JSON on standard input and output | `forge-testcore --core`, then `{"call": "load", "path": "game.test"}` |
| draw your own menu over a game in a Rust front end | forge-app's `shell::GameMenu` and `control::Control` | the front end's `src/game_menu.rs` |

Every way has the same calls, by the same names: `hello` lists them.

## See that it works

```sh
tools/c-example.sh                                    # the C example against the test core
cargo run -p forge-testcore --example step -- /tmp/x  # the Rust example
cargo test -p forge-testcore                          # the core's side, and the C API from Rust
```

A core keeps to the interface when forge-app's `library::check(core, game, folder)` passes with
one of its games. A front end shows every frame once, with its input, when the test core's
pictures say so: `forge_testcore::read` gives the frame's number and the buttons that were
held, and in C the frame's number is the colour of the dot at (8, 8), red being its low byte.

## Measure it

The test core costs almost nothing, so what a front end spends with it is the front end's: its
CPU time and wake-ups at 60 frames a second, in a window and paused. Measure a real core the same
way, and compare: [lean, from the core to the screen](https://github.com/emuforge/harness/blob/main/guides/frontends.md#lean-from-the-core-to-the-screen).

## What it cannot do yet

- A core that runs by itself (xbemu) cannot be a library: `emuforge_open` says `not_supported`.
- No emulator's published binary exports the C API yet: that comes with the one binary. The
  test core's library has it now.
- Pictures and sound of a game that `--core` runs are in its own window and on its own device.
