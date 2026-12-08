# `forge-wasm`: emuforge cores in WebAssembly

`forge-wasm` turns any stepped, CPU-rendered emuforge core into a standalone
`wasm32-unknown-unknown` binary with **zero host imports**, no Emscripten runtime, and no
`wasm-bindgen` glue.

An emulator's `apps/<id>-wasm` crate is one line:

```rust
forge_wasm::export!(nesemu::CORE);
```

## Using a core from JavaScript or TypeScript

Load any published `<id>.wasm` through [`js/emuforge-wasm.mjs`](js/emuforge-wasm.mjs)
(TypeScript types in [`js/emuforge-wasm.d.ts`](js/emuforge-wasm.d.ts)):

```js
import { loadCore, createAudioPlayer, mapGamepad } from "./emuforge-wasm.mjs";

const core = await loadCore("./nesemu.wasm");
// Self-describing manifest (no ROM needed): name, files, buttons, settings schema.
console.log(core.hello);

const session = core.open(romBytes, { name: "game.nes", settings: { region: "NTSC" } });
const audio = await createAudioPlayer(audioCtx); // AudioWorklet ring buffer + rate control

// Each frame:
const gp = mapGamepad(core.hello);
session.setInput(0, gp.buttons | keyMask, gp.axes);
session.step();
const { width, height, rgba } = session.picture(); // zero-copy Uint8ClampedArray
audio.push(session.sound());                       // continuous ring-buffered stereo PCM

// Settings, savestates, battery saves, and memory inspection:
session.set("region", "PAL");
const state = session.saveState();
if (session.saveDataDirty()) persistToIndexedDB(session.saveData());
```

## Browser front end requirements

When embedding a `forge-wasm` core in a browser page, follow these four rules to avoid audio
drift, missing controllers, and timing jitter:

- **Audio (continuous ring buffer + dynamic rate control):** Do not schedule a separate
  `AudioBufferSourceNode` per emulated frame. Console frame rates (such as 60.0988 Hz at
  32,000 Hz or 48,000 Hz) differ slightly from display refresh rates (59.94, 60.00, 120 Hz),
  so fixed-schedule chunks drift into underrun/overrun static within ~15–20 seconds and reset
  the browser resampler at every frame boundary. Use `createAudioPlayer(audioCtx)` (an
  `AudioWorkletNode` with continuous fractional-phase resampling and ±0.6% dynamic rate control
  around a ~60 ms cushion, falling back to `ScriptProcessorNode` in non-secure contexts such as
  `file://`). Only push audio once `audioCtx.state === "running"`, and call `audio.clear()` on
  reset or savestate load.
- **Gamepads (all slots, `hello.buttons`, iframe permissions):** Drive button mapping from
  `core.hello.buttons[i].pad` (`"south"`, `"east"`, `"west"`, `"north"`, `"l1"`, `"r1"`,
  `"l2"`, `"r2"`, `"select"`, `"start"`, `"up"`, `"down"`, `"left"`, `"right"`) via
  `mapGamepad(core.hello)` so one front end supports every core. Iterate **all** connected
  entries in `navigator.getGamepads()` rather than stopping at slot 0 (virtual HID devices can
  occupy slot 0 while the real controller sits at slot 1+). When running a core inside an
  `<iframe>`, set `allow="autoplay *; gamepad *; fullscreen *"`; for `srcdoc` iframes opened
  over `file://` (opaque origin), poll `navigator.getGamepads()` in the top-level document and
  forward the bitmask via `postMessage`.
- **Frame pacing:** Near 60 Hz (`dt` in ~14.5–18.8 ms), step one frame per `requestAnimationFrame`
  and let dynamic audio rate control absorb the small clock difference cleanly without
  micro-stutter. On high-refresh displays (> 70 Hz), use a fractional accumulator against
  `1000 / session.frameRate()`, clamping `dt` (e.g. `<= 50 ms`) and steps per callback (`<= 2`)
  so tab backgrounding never triggers a spiral of death.
- **Dynamic resolution:** `session.picture()` can change `width` and `height` mid-game (for
  example SNES hi-res 512×224 or interlaced 512×448 modes). Only resize the canvas / `ImageData`
  when dimensions change, and present at `session.aspect()` with `image-rendering: pixelated`.

## Running the conformance test

```bash
./tools/wasm-example.sh
```

This builds `forge-testcore` for `wasm32-unknown-unknown` and runs `js/test.mjs` under Node,
verifying zero Wasm imports, `hello`, `open`, stepping, RGBA pictures, stereo audio, settings,
savestates, battery saves, and memory read/write.
