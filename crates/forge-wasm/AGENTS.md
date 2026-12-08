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
import { loadCore } from "./emuforge-wasm.mjs";

const core = await loadCore("./nesemu.wasm");
// Self-describing manifest (no ROM needed): name, files, buttons, settings schema.
console.log(core.hello);

const session = core.open(romBytes, { name: "game.nes", settings: { region: "NTSC" } });

// Each frame:
session.setInput(0, pad1Buttons);
session.step();
const { width, height, rgba } = session.picture(); // zero-copy Uint8ClampedArray
const { frames, rate, pcm } = session.sound();     // zero-copy interleaved stereo Int16Array

// Settings, savestates, battery saves, and memory inspection:
session.set("region", "PAL");
const state = session.saveState();
if (session.saveDataDirty()) persistToIndexedDB(session.saveData());
```

## Running the conformance test

```bash
./tools/wasm-example.sh
```

This builds `forge-testcore` for `wasm32-unknown-unknown` and runs `js/test.mjs` under Node,
verifying zero Wasm imports, `hello`, `open`, stepping, RGBA pictures, stereo audio, settings,
savestates, battery saves, and memory read/write.
