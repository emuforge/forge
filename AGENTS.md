# emuforge/forge: foundation rules for agents and contributors

`forge` is the shared runtime foundation (`forge-app`, `forge-c`, `forge-disc`,
`forge-theme`, `forge-testcore`, and friends) used by every emuforge emulator and
frontend. Because every core and frontend inherits its CPU, GPU, audio, and idle
behavior from here, keep these performance invariants intact across all changes.

## 0. License boundary (`MPL-2.0`, strict)

- **`forge` is strictly `MPL-2.0`.** Never port, copy, translate, or reimplement
  code, data structures, or algorithms from `GPL-*` emulator repositories (such
  as `gcemu`, `ps2emu`, `xbemu`, etc.) or upstream GPL codebases (such as
  Dolphin, PCSX2, xemu, etc.) into `forge`.
- **No agent-written "clean-room" reimplementations after reading GPL code.** An
  agent or contributor that has read GPL source code cannot write a "clean-room"
  MPL-2.0 reimplementation in `forge`.
- **Format-specific GPL parsers stay inside the GPL emulator.** Keep shared
  `forge` crates (such as `forge_disc::opened::ReadAt`) strictly format-agnostic
  and built solely from permissive/public specifications and permissive
  dependencies; GPL emulators layer their format-specific readers on top of
  `forge_disc::opened::ReadAt` / `open_at`.

## 1. Idle sleep and event-loop efficiency

- **No unnecessary idle polling.** On desktop and mobile, when zero gamepads are
  connected (`!Gamepads::connected_any()`), wake only at the low-frequency
  hot-plug cadence (`PAD_HOTPLUG`, 500 ms) rather than 60 Hz, unless the active
  `View` explicitly requested an earlier `next()` deadline.
- **Never poll duplicate gamepad backends in-game.** While a game is running and
  the host menu is closed, skip polling `Shell`'s `Gilrs` instance (`App` already
  polls gamepads for the core).
- **Deduplicate OS window calls.** Cache last-set values such as cursor icon
  (`Shell::last_cursor`) and softbuffer surface size (`SoftState::surface_size`)
  so unchanged frames never issue redundant OS/windowing calls.
- **Zero-allocation gameplay hot loop.** Keep `App::turn()`, `update_overlay()`,
  and `Overlay::update()` allocation-free on steady frames (stack-format FPS
  strings and compare before cloning).

## 2. GPU UI rendering (`ui_gl.rs`, `ui_metal.rs`, `video.rs`, `video_metal.rs`, `android.rs`)

- **Merge solid/gradient UI batches.** Untextured UI primitives (`tex_id == None`)
  must stay merged into the active GPU draw batch whenever `clip` matches, rather
  than splitting a new draw call every time the previous command was textured.
- **Mark constant per-instance varyings `flat`.** Per-instance rectangle, UV,
  color, and parameter varyings in GLSL (`ui_gl.rs`) and Metal (`ui_metal.rs`)
  stay `flat` / `[[flat]]` to avoid wasted fragment interpolation.
- **Reuse per-frame GPU buffers.** Reuse `UiFrame` across frames (including in
  `standalone/android.rs`), reuse `UiBatches`, and cycle the ring of
  instance buffers on Metal rather than allocating a new GPU buffer per frame.
- **Draw the same on both.** A change to one shader of the interface, or to what
  `UiBatches` hands over, is made in GLSL and in Metal. `ui_metal.rs` has tests that
  draw on a Mac's GPU: `cargo test -p forge-app ui_metal` there.
- **Prefer GPU pause overlays over full-screen CPU uploads.** Keep
  `GameMenu::draw_gpu` wired through `Video::draw_ui_over(&UiFrame)` so pause
  menus composite over the paused game texture in VRAM without CPU-rasterizing
  and re-uploading the full framebuffer.
- **A bar over a running game is a display list that the GPU keeps.** `GameBar::draw_gpu`
  records it when it changed, `Video::set_ui_over` uploads its instances once, and every
  picture of the game is drawn with it. New pictures in it, such as cameras, are uploads
  alone (`GameBar::pictures`, `Video::update_ui_textures`): they record nothing. The painter
  (`GameBar::draw`) is for windows without a GPU.
- **Let the game's next picture show what the host changed.** `Video::show()` waits
  for the screen, so a bar or a layer over a running game goes through
  `App::host_changed()`: a drawing of its own for each change takes the game's turns.
- **Keep software blitting integer-fast.** In `video.rs` `show_soft()`, keep
  16.16 fixed-point horizontal stepping and shift-multiply `div255` (no per-pixel
  integer division), and keep the `if (first == last)` fast-path in the `PICTURE`
  shader.

## 3. Audio, FFI, and ROM file loading

- **Cache-line-pad and batch the audio ring (`audio.rs`).** Keep `put` and `taken`
  cursors `#[repr(align(64))]` to prevent false sharing between emulation and audio
  callback threads, and transfer samples via `put_batch` / `take_batch` (one
  atomic store per frame/period instead of one per sample).
- **Never leak FFI wrappers on repeated lookups (`forge-c/src/host.rs`).**
  `Found::core()` caches its `Core` descriptor in `Arc<OnceLock<Core>>` rather
  than calling `Box::leak` on every invocation.
- **Do not decompress unused `.zip` companions during ROM identification
  (`files.rs`).** Keep `read_game_named()` separate from
  `read_game_named_with_companions()` so library scanning and hashing only read
  the primary ROM entry.

## 4. Shared CPU, video, and sound chip cores

Write new CPU, video, and sound crates fast from day one so emulators do not
need post-hoc optimization rounds on obvious hot loops:

- **Defer optional timing and timer bookkeeping off the per-instruction path.**
  Keep pure, lazy evaluation for bus-optional hooks (such as `forge-m68000`
  `latch_point` via `compute_irq_sample(&self)`, dead-code eliminated whenever
  a bus uses the default `ipl_sampled`). For on-chip MCU timers (such as
  `forge-v30` V25/V35), accumulate elapsed cycles and flush only on expiration,
  SFR writes, `STOP`, or savestate save, and fast-forward halted CPUs to the
  next timer event.
- **Inline tiny hot checks, outline outer run loops and slow paths.** Put
  `#[inline(always)]` on small fast-path interrupt/fetch guards (e.g.
  `level == 0 && !nmi_pending`), mark exception/prefetch/slow paths `#[cold]`,
  and keep outer `run_body` loops outlined (`#[inline(never)]`) so multi-CPU
  board `step_frame` functions do not blow out L1 I-cache. Keep hot decoded
  operand structs compact (e.g. 4-byte `RmLoc`).
- **Cache derived model/window invariants and use O(1) tables.** Avoid repeated
  model-enum matches or loops in per-instruction helpers (use cached window
  masks, bitmask prefix checks, shift-based O(1) prefetch queue math, and small
  fixed-clock lookup tables; always refresh caches on `reset`, config writes,
  and `Stateful::load`).
- **Span-oriented video and bounds-free slices.** Render tilemaps and fix
  layers in horizontal tile spans with power-of-two masking (`& (n - 1)` when
  `n.is_power_of_two()`, `% n` fallback), fixed-size palette/pixel array slices
  (`&[[u8; 4]; 16]`, `as_chunks_mut::<4>().0`), empty-row skips, and `.fill()`
  / `.copy_within()` instead of per-pixel modulo and bounds checks.

## 5. Verification before committing

Run in `repos/forge`:

```sh
cargo fmt --check
cargo clippy -p forge-app -p forge-c --all-targets -- -D warnings
cargo test -p forge-app -p forge-c
```

Also cross-check platform-gated `forge-app` code on Linux (no NDK or Xcode SDK
required) before committing any change to `forge-app`:

```sh
cargo clippy -p forge-app --lib --target aarch64-linux-android -- -D warnings
cargo clippy -p forge-app --lib --target aarch64-linux-android --features scan -- -D warnings
cargo clippy -p forge-app -p forge-jit-memory --lib --tests --target aarch64-apple-darwin -- -D warnings
cargo clippy -p forge-app --lib --tests --target aarch64-apple-ios -- -D warnings
cargo clippy -p forge-app --lib --target wasm32-unknown-unknown -- -D warnings
```

See also [crates/forge-c/AGENTS.md](crates/forge-c/AGENTS.md) for C API and core
integration details.

## 6. Android's events and fingers (`standalone/android.rs`, `standalone/android/`)

- **Set no window flag inside `poll_events`.** android-activity holds its lock for reading while
  it tells an event, and `set_window_flags` wants it for writing: the app stands still for good.
  `App::awake` changes after the events are read.
- **Tell a finger as the desktop does.** A `Down` comes without a `Move` before it: a view knows a
  finger from a mouse by that, and shows on the first tap what a mouse shows by hovering.
