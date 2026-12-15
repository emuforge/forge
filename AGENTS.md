# emuforge/forge: foundation rules for agents and contributors

`forge` is the shared runtime foundation (`forge-app`, `forge-c`, `forge-disc`,
`forge-theme`, `forge-testcore`, and friends) used by every emuforge emulator and
frontend. Because every core and frontend inherits its CPU, GPU, audio, and idle
behavior from here, keep these performance invariants intact across all changes.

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

## 2. GPU UI rendering (`ui_gl.rs`, `video.rs`, `video_metal.rs`, `android.rs`)

- **Merge solid/gradient UI batches.** Untextured UI primitives (`tex_id == None`)
  must stay merged into the active GPU draw batch whenever `clip` matches, rather
  than splitting a new draw call every time the previous command was textured.
- **Mark constant per-instance varyings `flat`.** Per-instance rectangle, UV,
  color, and parameter varyings in GLSL (`ui_gl.rs`) and Metal (`video_metal.rs`)
  stay `flat` / `[[flat]]` to avoid wasted fragment interpolation.
- **Reuse per-frame GPU buffers.** Reuse `UiFrame` across frames (including in
  `standalone/android.rs`), reuse `ui_instances` / `ui_batches` vectors, and
  cycle the 3-slot `ui_vbo` ring on Metal rather than allocating a new GPU buffer
  per frame.
- **Prefer GPU pause overlays over full-screen CPU uploads.** Keep
  `GameMenu::draw_gpu` wired through `Video::draw_ui_over(&UiFrame)` so pause
  menus composite over the paused game texture in VRAM without CPU-rasterizing
  and re-uploading the full framebuffer.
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

## 4. Verification before committing

Run in `repos/forge`:

```sh
cargo fmt --check
cargo clippy -p forge-app -p forge-c --all-targets -- -D warnings
cargo test -p forge-app -p forge-c
```

See also [crates/forge-c/AGENTS.md](crates/forge-c/AGENTS.md) for C API and core
integration details.
