// Conformance test for forge-wasm + emuforge-wasm.mjs against forge_testcore.wasm.
// Usage: node crates/forge-wasm/js/test.mjs <path/to/forge_testcore.wasm>

import assert from "node:assert/strict";
import fs from "node:fs";
import { loadCore, EmuforgeError } from "./emuforge-wasm.mjs";

const wasmPath = process.argv[2];
if (!wasmPath) {
  console.error("usage: node test.mjs <forge_testcore.wasm>");
  process.exit(2);
}

const bytes = fs.readFileSync(wasmPath);

// 1) Must be a standalone, zero-import WebAssembly module.
const mod = new WebAssembly.Module(bytes);
const imports = WebAssembly.Module.imports(mod);
assert.deepEqual(imports, [], `expected zero Wasm imports, got: ${JSON.stringify(imports)}`);

const core = await loadCore(mod);

// 2) Self-describing hello manifest (no ROM needed).
assert.equal(core.hello.interface, "0.1");
assert.equal(core.hello.emulator.name, "forge-testcore");
assert.ok(Array.isArray(core.hello.buttons) && core.hello.buttons.length === 8);
assert.ok(Array.isArray(core.hello.settings) && core.hello.settings.length >= 3);

// 3) Open a game with an initial setting override.
const session = core.open(new Uint8Array([1, 2, 3, 4]), {
  name: "smoke.test",
  settings: { colour: "Green" },
});
assert.equal(session.frameRate(), 60);
assert.ok(session.aspect() > 1.0);

const events0 = session.drainEvents();
assert.equal(events0[0]?.event, "game_started");

// 4) Step frames with button input and verify deterministic picture & stereo sound.
const startBit = 1 << 7; // start is button index 7 in forge-testcore
session.setInput(0, startBit);
session.step();
const pic1 = session.picture();
assert.equal(pic1.width, 256);
assert.equal(pic1.height, 224);
assert.equal(pic1.rgba.length, 256 * 224 * 4);
// Frame 1 encoded in top-left pixel RGB (low, mid, high).
assert.equal(pic1.rgba[0], 1);
assert.equal(pic1.rgba[1], 0);
assert.equal(pic1.rgba[2], 0);

const snd1 = session.sound();
assert.equal(snd1.rate, 48000);
assert.equal(snd1.frames, 800);
assert.equal(snd1.pcm.length, 1600);

// 5) Battery save RAM + dirty flag.
assert.equal(session.saveDataDirty(), true);
assert.equal(session.saveDataDirty(), false);
const saveBytes = session.saveData();
assert.ok(saveBytes && saveBytes.length === 4);
assert.equal(new DataView(saveBytes.buffer).getUint32(0, true), 1);

// 6) Savestate round-trip + determinism.
const stateAt1 = session.saveState();
assert.ok(stateAt1.length > 0);
session.setInput(0, 0);
for (let i = 0; i < 5; i++) session.step();
assert.equal(session.picture().rgba[0], 6);

session.loadState(stateAt1);
assert.equal(session.picture().rgba[0], 1);
const frame1Hash = session.picture().rgba.slice();
session.step();
assert.equal(session.picture().rgba[0], 2);

// Restore battery save data.
const customSave = new Uint8Array(4);
new DataView(customSave.buffer).setUint32(0, 42, true);
assert.equal(session.loadSaveData(customSave), true);
assert.equal(session.saveDataDirty(), false);
assert.equal(new DataView(session.saveData().buffer).getUint32(0, true), 42);

// 7) Live settings (`at_reset: false`) and deferred settings (`at_reset: true`).
const resImmediate = session.set("colour", "Red");
assert.equal(resImmediate.waits, false);
const regionSetting = core.hello.settings.find((s) => s.id === "region");
assert.ok(regionSetting && regionSetting.at_reset && regionSetting.choices.length >= 2);
const resDeferred = session.set("region", regionSetting.choices[1]);
assert.equal(resDeferred.waits, true);
const resetRes = session.reset(false);
assert.equal(resetRes.how, "power"); // deferred setting forces power-cycle reset

// 8) Memory read / write (cheats / RetroAchievements).
const mems = session.memory();
assert.equal(mems[0].name, "ram");
const before = session.readMemory("ram", 0, 8);
assert.equal(before.data.length, 16);
const written = session.writeMemory("ram", 4, "40000000");
assert.equal(written.written, 4);
assert.equal(session.readMemory("ram", 4, 4).data, "40000000");

// 9) Bad call returns EmuforgeError cleanly.
assert.throws(() => session.set("no_such_setting", 1), EmuforgeError);

// 10) Reloading state with the same settings produces bit-identical pixels.
session.set("colour", "Green");
session.loadState(stateAt1);
assert.equal(
  Buffer.compare(Buffer.from(session.picture().rgba), Buffer.from(frame1Hash)),
  0,
  "reloaded state pixels must match bit-for-bit",
);

session.close();
console.log(`forge-wasm conformance OK (${(bytes.length / 1024).toFixed(1)} KiB, 0 imports)`);
