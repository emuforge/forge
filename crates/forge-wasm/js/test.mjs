// Conformance test for forge-wasm + emuforge-wasm.mjs against forge_testcore.wasm.
// Usage: node crates/forge-wasm/js/test.mjs <path/to/forge_testcore.wasm>

import assert from "node:assert/strict";
import fs from "node:fs";
import zlib from "node:zlib";
import { loadCore, EmuforgeError, FileReader, mapGamepad } from "./emuforge-wasm.mjs";
import {
  parseVec1Header,
  decodeOvrOverlay,
  registerGpuRenderer,
  registeredGpuFormats,
  VEC1_HEADER_BYTES,
  VEC1_SEGMENT_BYTES,
  VEC1_FLAG_CLEAR_PERSISTENCE,
} from "./emuforge-gpu.mjs";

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
assert.ok(core.hello.emulator.files.includes("test") && core.hello.emulator.files.includes("zip"));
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
assert.equal(session.supportsGpuPackets, true);
assert.equal(session.gpuPacket(), null);
session.setViewport(1024, 896);
session.setGpuFormats(["VEC1"]);
assert.equal(session.gpuPacket(), null, "CPU-only testcore ignores VEC1 and keeps RGBA pixels");
session.setGpuFormats([]);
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

// 10a) A game from files that the host reads as they are needed, through the function table.
{
  assert.equal(core.readsFiles, true, "the core exports its function table");
  const files = new FileReader([
    { name: "Folder/Smoke.TEST", bytes: new Uint8Array([1, 2, 3, 4]) },
    { name: "other.test", bytes: new Uint8Array([9]) },
  ]);
  const same = core.open(new Uint8Array([1, 2, 3, 4]), { name: "smoke.test" });
  const read = core.openFiles(files, "folder/smoke.test", { settings: { colour: "Red" } });
  assert.equal(read.call({ call: "info" }).game.id, same.call({ call: "info" }).game.id);
  read.step();
  assert.equal(read.picture().width, 256);
  assert.throws(() => core.openFiles(files, "none.test"), EmuforgeError);
  const broken = { list: () => [{ name: "a.test", size: 4 }], read: () => false };
  assert.throws(() => core.openFiles(broken, "a.test"), EmuforgeError);
  assert.throws(() => read.insertDiscFiles(files, "other.test"), EmuforgeError);
  read.close();
  same.close();
}

// 10b) Opening a deflate-compressed .zip directly in Wasm (zero host imports) and rejecting zipped .cue.
{
  const crc32 = (buf) => {
    let c = 0xffffffff;
    for (const b of buf) {
      c ^= b;
      for (let i = 0; i < 8; i++) c = (c >>> 1) ^ (0xedb88320 & -(c & 1));
    }
    return (c ^ 0xffffffff) >>> 0;
  };
  const makeZip = (entries) => {
    const locals = [];
    const centrals = [];
    let offset = 0;
    for (const { name, data, deflate = true } of entries) {
      const nameBuf = Buffer.from(name, "utf8");
      const raw = Buffer.from(data);
      const comp = deflate ? zlib.deflateRawSync(raw) : raw;
      const method = deflate ? 8 : 0;
      const crc = crc32(raw);

      const local = Buffer.alloc(30 + nameBuf.length);
      local.writeUInt32LE(0x04034b50, 0);
      local.writeUInt16LE(20, 4);
      local.writeUInt16LE(method, 8);
      local.writeUInt32LE(crc, 14);
      local.writeUInt32LE(comp.length, 18);
      local.writeUInt32LE(raw.length, 22);
      local.writeUInt16LE(nameBuf.length, 26);
      nameBuf.copy(local, 30);
      locals.push(local, comp);

      const cd = Buffer.alloc(46 + nameBuf.length);
      cd.writeUInt32LE(0x02014b50, 0);
      cd.writeUInt16LE(20, 4);
      cd.writeUInt16LE(20, 6);
      cd.writeUInt16LE(method, 10);
      cd.writeUInt32LE(crc, 16);
      cd.writeUInt32LE(comp.length, 20);
      cd.writeUInt32LE(raw.length, 24);
      cd.writeUInt16LE(nameBuf.length, 28);
      cd.writeUInt32LE(offset, 42);
      nameBuf.copy(cd, 46);
      centrals.push(cd);
      offset += local.length + comp.length;
    }
    const cdBuf = Buffer.concat(centrals);
    const eocd = Buffer.alloc(22);
    eocd.writeUInt32LE(0x06054b50, 0);
    eocd.writeUInt16LE(entries.length, 8);
    eocd.writeUInt16LE(entries.length, 10);
    eocd.writeUInt32LE(cdBuf.length, 12);
    eocd.writeUInt32LE(offset, 16);
    return Buffer.concat([...locals, cdBuf, eocd]);
  };

  const zippedRom = makeZip([{ name: "smoke.test", data: Uint8Array.from([1, 2, 3, 4]) }]);
  const zSession = core.open(zippedRom, { name: "smoke.zip" });
  zSession.step();
  assert.equal(zSession.picture().rgba[0], 1);
  zSession.close();

  const zippedCue = makeZip([
    { name: "disc.cue", data: Buffer.from('FILE "disc.bin" BINARY\n') },
    { name: "disc.bin", data: Buffer.alloc(64) },
  ]);
  assert.throws(() => core.open(zippedCue, { name: "disc.zip" }), EmuforgeError);
}

// 11) Generic W3C Gamepad mapper (`mapGamepad`) using `hello.buttons`.
{
  const makeBtns = (pressedIndices, analogValues = {}) =>
    Array.from({ length: 16 }, (_, i) => ({
      pressed: pressedIndices.includes(i),
      value: analogValues[i] ?? (pressedIndices.includes(i) ? 1 : 0),
    }));

  // Slot 0 is null (phantom/empty), active controller is in slot 1.
  const gp1 = {
    connected: true,
    mapping: "standard",
    buttons: makeBtns([0, 9, 12], { 6: 0.9 }), // south, start, up, L2 analog trigger
    axes: [0.5, -1.0, -0.25, 0.5],
  };
  const nesHello = {
    buttons: [
      { name: "a", pad: "east" },
      { name: "b", pad: "south" },
      { name: "select", pad: "select" },
      { name: "start", pad: "start" },
      { name: "up", pad: "up" },
      { name: "down", pad: "down" },
      { name: "left", pad: "left" },
      { name: "right", pad: "right" },
    ],
  };
  const mappedNes = mapGamepad(nesHello, [null, gp1]);
  // b(bit 1), start(bit 3), up(bit 4), right(bit 7 from lx=+0.5)
  assert.equal(mappedNes.buttons, (1 << 1) | (1 << 3) | (1 << 4) | (1 << 7));
  assert.deepEqual(mappedNes.axes, [16384, 32767, -8192, -16384]);

  // L2 trigger falls back to l1 only when the core does not expose l2 itself.
  const snesLike = [{ name: "l", pad: "l1" }];
  assert.equal(mapGamepad(snesLike, [gp1]).buttons, 1);
  const dualShoulder = [{ name: "l1", pad: "l1" }, { name: "l2", pad: "l2" }];
  assert.equal(mapGamepad(dualShoulder, [gp1]).buttons, 1 << 1);

  // Explicit player selection skips null/disconnected slots.
  const gp0 = { connected: false, mapping: "standard", buttons: makeBtns([1]), axes: [0, 0] };
  const gp2 = { connected: true, mapping: "standard", buttons: makeBtns([1]), axes: [0, 0] };
  assert.equal(mapGamepad(nesHello, [gp0, gp1, gp2], { player: 1 }).buttons, 1 << 0); // east -> a
}

// 12) Reusable GPU packet helpers (`emuforge-gpu.mjs`).
{
  const pkt = new Uint8Array(VEC1_HEADER_BYTES + 2 * VEC1_SEGMENT_BYTES);
  const view = new DataView(pkt.buffer);
  pkt.set([0x56, 0x45, 0x43, 0x31], 0); // "VEC1"
  view.setUint32(4, 1, true);
  view.setUint32(8, VEC1_FLAG_CLEAR_PERSISTENCE, true);
  view.setUint32(12, 2, true);
  view.setFloat32(16, 18000, true);
  view.setFloat32(20, 0.42, true);
  view.setFloat32(24, 1.2, true);
  view.setFloat32(28, 0.7, true);
  view.setFloat32(32, 2.0, true);
  view.setFloat32(36, 0.949, true);
  view.setFloat32(40, 0.973, true);
  view.setFloat32(44, 1.0, true);
  const hdr = parseVec1Header(pkt);
  assert.equal(hdr.magic, "VEC1");
  assert.equal(hdr.version, 1);
  assert.equal(hdr.clearPersistence, true);
  assert.equal(hdr.segmentCount, 2);
  assert.equal(hdr.maxCoord, 18000);
  assert.ok(Math.abs(hdr.persistence - 0.42) < 1e-5);
  assert.equal(hdr.bloomLevel, 2.0);

  // OVR ABGR4444 decoder (540 x 2 pixels)
  const ovr = new Uint8Array(540 * 2 * 2);
  const ovrView = new DataView(ovr.buffer);
  ovrView.setUint16(0, 0xf842, true); // A=15, B=8, G=4, R=2
  const decoded = decodeOvrOverlay(ovr);
  assert.equal(decoded.width, 540);
  assert.equal(decoded.height, 2);
  assert.deepEqual([...decoded.rgba.slice(0, 4)], [34, 68, 136, 255]);

  // Plugin registry supports built-in VEC1 plus per-core custom formats.
  assert.ok(registeredGpuFormats("webgpu").includes("VEC1"));
  assert.ok(registeredGpuFormats("webgl2").includes("VEC1"));
  registerGpuRenderer("TST1", { webgpu: () => ({ present() {} }) });
  assert.ok(registeredGpuFormats("webgpu").includes("TST1"));
  assert.ok(!registeredGpuFormats("webgl2").includes("TST1"));
}

console.log(`forge-wasm conformance OK (${(bytes.length / 1024).toFixed(1)} KiB, 0 imports)`);
