/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

// Shared zero-dependency Web Worker runtime for emuforge WebAssembly cores (interface 0.1).
// Supports 2D RGBA cores, stateful hardware-3D GPU packet cores (PVR2, PS1G, N64R, DS3D, VEC1)
// with incremental-delta backpressure, HTTP Range disc streaming via FileReader, companion files,
// battery saves, memory cards, save states, live settings, and multi-player input.
import { loadCore, FileReader } from "./emuforge-wasm.mjs";

let session = null;
let core = null;
let timer = null;
let immediateChannel = null;
let immediatePending = false;
let running = false;
let paused = false;
let fastForward = false;
let frameMs = 1000 / 60;
let lastSaveAt = 0;
let lastStatsAt = 0;
let statsFrames = 0;
let statsStepMs = 0;
let lastControllerCheckAt = 0;
let lastController = null;

// Minimum hold duration (in frames) for brief taps so polling games never miss an edge.
const TAP = 3;
const held = new Map();
let frame = 0;
const pointer = { dot: null, buttons: [false, false], until: [0, 0] };

// CPU RGBA cores skip queued frames if the main thread is busy; stateful GPU packet cores
// carry incremental VRAM/texture deltas and apply backpressure instead of dropping packets.
let pictureOut = false;
let gpuPacketMode = false;
let gpuInFlight = 0;
let waitingGpuBackpressure = false;
let wakeLoop = null;

function holdTaps() {
  for (const [player, { buttons, axes, until }] of held) {
    let mask = buttons;
    for (const [bit, end] of until) {
      if (frame < end) mask |= bit;
      else until.delete(bit);
    }
    session.setInput(player, mask, axes);
  }
  const { dot, buttons, until } = pointer;
  session.setPointer(
    dot,
    buttons.map((down, i) => down || frame < until[i]),
  );
  frame++;
}

function readerOf(source) {
  const files = Array.isArray(source.files) && source.files.length > 0
    ? source.files
    : [{ name: source.name, bytes: source.bytes }];
  const streamed = Boolean(files.some((f) => Boolean(f.url)));
  return new FileReader(
    files,
    streamed
      ? {
          onWaitStart: (name, offset) => self.postMessage({ type: "disc_wait", waiting: true, name, offset }),
          onWaitEnd: (ms) => self.postMessage({ type: "disc_wait", waiting: false, ms }),
        }
      : {},
  );
}

function openSource(loadedCore, source, options) {
  const hasMultiFiles = Array.isArray(source.files) && source.files.length > 0;
  if (hasMultiFiles || source.isDisc) {
    if (loadedCore.readsFiles) {
      return loadedCore.openFiles(readerOf(source), source.name, options);
    }
    if (hasMultiFiles && !source.bytes) {
      const primary = source.files.find((f) => f.name === source.name) || source.files[0];
      if (primary && primary.bytes) {
        return loadedCore.open(primary.bytes, options);
      }
      throw new Error("This core does not support streamed multi-file discs");
    }
  }
  return loadedCore.open(source.bytes, options);
}

function flushDirtyPersistence(note) {
  if (!session) return;
  try {
    const force = note === "exit" || note === "manual";
    if (force || session.saveDataDirty()) {
      const save = session.saveData();
      if (save && save.byteLength > 0) {
        const copy = save.slice();
        self.postMessage(
          { type: "save", kind: "battery", bytes: copy.buffer, note },
          [copy.buffer],
        );
      }
    }
    if (typeof session.cardDirty === "function" && typeof session.card === "function") {
      for (let port = 0; port < 4; port++) {
        if (force || session.cardDirty(port)) {
          const data = session.card(port);
          if (data && data.byteLength > 0) {
            const copy = data.slice();
            self.postMessage(
              { type: "save", kind: "card", port, bytes: copy.buffer, note },
              [copy.buffer],
            );
          }
        }
      }
    }
  } catch {
    // ignore persistence errors during teardown
  }
}

function stop() {
  held.clear();
  pointer.dot = null;
  pointer.buttons = [false, false];
  pointer.until = [0, 0];
  pictureOut = false;
  gpuPacketMode = false;
  gpuInFlight = 0;
  waitingGpuBackpressure = false;
  wakeLoop = null;
  running = false;
  paused = false;
  if (timer !== null) {
    clearTimeout(timer);
    timer = null;
  }
  immediatePending = false;
  if (immediateChannel) {
    immediateChannel.port1.onmessage = null;
    immediateChannel.port1.close();
    immediateChannel.port2.close();
    immediateChannel = null;
  }
  if (session) {
    flushDirtyPersistence("exit");
    try {
      session.close();
    } catch {
      // ignore close errors
    }
    session = null;
  }
}

function emitFrame(force = false) {
  const snd = session.sound();
  let pcm = null;
  const soundRate = snd && snd.rate > 0 ? snd.rate : 48000;
  if (!fastForward && snd && snd.frames > 0) {
    pcm = new Int16Array(snd.pcm).slice().buffer;
  }
  if (session.supportsGpuPackets && gpuPacketMode) {
    const gp = session.gpuPacket();
    if (gp && gp.bytes && gp.bytes.byteLength > 0) {
      gpuInFlight++;
      const packet = gp.bytes.slice().buffer;
      const { format, width, height } = gp;
      self.postMessage(
        { type: "gpu_frame", format, width, height, aspect: session.aspect(), packet, pcm, soundRate },
        pcm ? [packet, pcm] : [packet],
      );
      return;
    }
  }
  if (pictureOut && !force) {
    if (pcm) self.postMessage({ type: "sound", pcm, soundRate }, [pcm]);
    return;
  }
  pictureOut = true;
  const pic = session.picture();
  const rgba = new Uint8Array(pic.rgba).slice().buffer;
  const { width, height } = pic;
  self.postMessage(
    { type: "frame", width, height, aspect: session.aspect(), rgba, pcm, soundRate },
    pcm ? [rgba, pcm] : [rgba],
  );
}

function stepLoop() {
  let nextAt = performance.now();
  if (!immediateChannel && typeof MessageChannel !== "undefined") {
    immediateChannel = new MessageChannel();
  }
  const schedule = (delay) => {
    if (delay <= 0 && immediateChannel) {
      if (!immediatePending) {
        immediatePending = true;
        immediateChannel.port2.postMessage(null);
      }
    } else {
      timer = setTimeout(tick, delay);
    }
  };
  const tick = () => {
    timer = null;
    immediatePending = false;
    waitingGpuBackpressure = false;
    if (!running || !session) return;
    if (paused) {
      timer = setTimeout(tick, 50);
      nextAt = performance.now();
      return;
    }
    if (gpuPacketMode && gpuInFlight >= 2) {
      waitingGpuBackpressure = true;
      timer = setTimeout(tick, 16);
      nextAt = performance.now();
      return;
    }
    try {
      const steps = fastForward ? 2 : 1;
      const t0 = performance.now();
      if (gpuPacketMode) {
        for (let i = 0; i < steps; i++) {
          holdTaps();
          session.step();
          emitFrame();
        }
      } else {
        for (let i = 0; i < steps; i++) {
          holdTaps();
          session.step();
        }
        emitFrame();
      }
      statsStepMs += performance.now() - t0;
      statsFrames += steps;

      const now = performance.now();
      if (now - lastStatsAt >= 500) {
        const dt = Math.max(1, now - lastStatsAt);
        const fps = (statsFrames * 1000) / dt;
        const avgStepMs = statsFrames > 0 ? statsStepMs / statsFrames : 0;
        const memoryBytes = core?.memory?.buffer?.byteLength || 0;
        self.postMessage({ type: "stats", fps, stepMs: avgStepMs, memoryBytes });
        statsFrames = 0;
        statsStepMs = 0;
        lastStatsAt = now;
      }

      if (now - lastControllerCheckAt >= 1000) {
        lastControllerCheckAt = now;
        try {
          const info = session.call({ call: "info" }) || {};
          const ctrl = info.controller ?? null;
          if (ctrl !== lastController) {
            lastController = ctrl;
            self.postMessage({ type: "controller", controller: ctrl });
          }
        } catch {
          // ignore cores that do not report dynamic controller state
        }
      }

      if (now - lastSaveAt > 5000) {
        flushDirtyPersistence("auto");
        lastSaveAt = now;
      }

      nextAt += frameMs;
      const delay = Math.max(0, nextAt - performance.now());
      if (performance.now() - nextAt > frameMs * 4) {
        nextAt = performance.now();
      }
      schedule(delay);
    } catch (e) {
      running = false;
      self.postMessage({ type: "error", message: String(e?.message || e) });
    }
  };
  if (immediateChannel) {
    immediateChannel.port1.onmessage = tick;
  }
  wakeLoop = () => {
    if (!running || !session || paused || !waitingGpuBackpressure) return;
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    schedule(0);
  };
  tick();
}

self.onmessage = async (ev) => {
  const msg = ev.data || {};
  if (msg.type === "load") {
    stop();
    try {
      const target = msg.coreBytes ?? msg.coreModule ?? msg.coreUrl;
      core = await loadCore(target);
      self.postMessage({
        type: "hello",
        hello: core.hello,
        readsFiles: Boolean(core.readsFiles),
      });
    } catch (e) {
      self.postMessage({ type: "error", message: String(e?.message || e) });
    }
  } else if (msg.type === "start") {
    if (!core) {
      self.postMessage({ type: "error", message: "Core not loaded" });
      return;
    }
    stop();
    try {
      const localSec = Math.floor(Date.now() / 1000) - new Date().getTimezoneOffset() * 60;
      core.setTime(localSec);
      const gpuFormats = Array.isArray(msg.gpuFormats) ? msg.gpuFormats : undefined;
      session = openSource(core, msg.source, {
        name: msg.name || msg.source?.name || "game",
        files: msg.companionFiles || msg.files,
        settings: msg.coreSettings,
        gpuFormats,
        viewport: Array.isArray(msg.viewport) ? msg.viewport : undefined,
      });
      session.plug(1);
      if (msg.saveBytes && msg.saveBytes.byteLength > 0) {
        try {
          session.loadSaveData(msg.saveBytes);
        } catch {
          // ignore mismatched save size
        }
      }
      if (msg.cards && typeof session.loadCard === "function") {
        for (const [portKey, bytes] of Object.entries(msg.cards)) {
          const port = Number(portKey);
          if (Number.isInteger(port) && bytes && bytes.byteLength > 0) {
            try {
              session.loadCard(port, bytes);
            } catch {
              // ignore mismatched card image
            }
          }
        }
      }
      const fps = session.frameRate() || 60;
      frameMs = 1000 / fps;
      const snd = session.sound();
      gpuPacketMode = Boolean(session.supportsGpuPackets && gpuFormats && gpuFormats.length > 0);
      gpuInFlight = 0;
      waitingGpuBackpressure = false;
      running = true;
      paused = false;
      fastForward = false;
      statsFrames = 0;
      statsStepMs = 0;
      lastSaveAt = performance.now();
      lastStatsAt = lastSaveAt;
      lastControllerCheckAt = lastSaveAt;
      let info = {};
      try {
        info = session.call({ call: "info" }) || {};
      } catch {
        info = {};
      }
      let saveBytes = 0;
      try {
        const sram = typeof session.saveData === "function" ? session.saveData() : null;
        if (sram && sram.byteLength > 0) saveBytes = sram.byteLength;
      } catch {
        saveBytes = 0;
      }
      lastController = info.controller ?? null;
      self.postMessage({
        type: "ready",
        info,
        fps,
        soundRate: snd ? snd.rate : 48000,
        gpuPacketMode,
        saveBytes,
        settings: typeof session.settings === "function" ? session.settings() : core.hello.settings,
      });
      stepLoop();
    } catch (e) {
      self.postMessage({ type: "error", message: String(e?.message || e) });
    }
  } else if (msg.type === "input") {
    if (session) {
      const player = msg.player || 0;
      if (!held.has(player) && player > 0) session.plug((1 << (player + 1)) - 1);
      const before = held.get(player) || { buttons: 0, axes: [0, 0, 0, 0], until: new Map() };
      if (msg.triggers && typeof session.setTriggers === "function") {
        session.setTriggers(player, msg.triggers);
      }
      const buttons = msg.buttons || 0;
      for (let bits = buttons & ~before.buttons; bits; bits &= bits - 1) {
        before.until.set(bits & -bits, frame + TAP);
      }
      held.set(player, { ...before, buttons, axes: msg.axes || [0, 0, 0, 0] });
    }
  } else if (msg.type === "shown") {
    pictureOut = false;
    if (gpuInFlight > 0) gpuInFlight--;
    if (gpuPacketMode && gpuInFlight < 2 && waitingGpuBackpressure && wakeLoop) {
      wakeLoop();
    }
  } else if (msg.type === "viewport") {
    if (session && typeof session.setViewport === "function") {
      const w = Math.max(1, Number(msg.width) | 0);
      const h = Math.max(1, Number(msg.height) | 0);
      try {
        session.setViewport(w, h);
      } catch {
        // ignore if unsupported
      }
    }
  } else if (msg.type === "gpu_feedback") {
    if (session && msg.format && msg.bytes && typeof session.gpuFeedback === "function") {
      try {
        session.gpuFeedback(msg.format, new Uint8Array(msg.bytes));
      } catch {
        // ignore stale feedback after reset/close
      }
    }
  } else if (msg.type === "pointer") {
    if (session) {
      pointer.dot = msg.dot;
      const buttons = msg.buttons || [false, false];
      buttons.forEach((down, i) => {
        if (down && !pointer.buttons[i]) pointer.until[i] = frame + TAP;
      });
      pointer.buttons = buttons;
    }
  } else if (msg.type === "pause") {
    paused = Boolean(msg.paused);
  } else if (msg.type === "fast_forward") {
    fastForward = Boolean(msg.on);
  } else if (msg.type === "request_battery_save") {
    flushDirtyPersistence(msg.note || "manual");
  } else if (msg.type === "export_save") {
    const save = session?.saveData();
    if (save?.byteLength) {
      const copy = save.slice();
      self.postMessage({ type: "export", bytes: copy.buffer }, [copy.buffer]);
    } else {
      self.postMessage({ type: "export", bytes: null });
    }
  } else if (msg.type === "import_save") {
    if (session && msg.bytes) {
      try {
        const ok = session.loadSaveData(msg.bytes);
        self.postMessage({ type: "save_imported", ok: Boolean(ok) });
      } catch (e) {
        self.postMessage({ type: "save_imported", ok: false, error: String(e?.message || e) });
      }
    }
  } else if (msg.type === "save_state") {
    if (session) {
      try {
        const state = session.saveState();
        if (state && state.byteLength > 0) {
          const copy = state.slice();
          self.postMessage(
            { type: "save", kind: "state", slot: msg.slot ?? 0, bytes: copy.buffer, note: msg.note || "" },
            [copy.buffer],
          );
        } else {
          self.postMessage({
            type: "state_save_error",
            slot: msg.slot ?? 0,
            error: "Save state is empty or unsupported by this core",
          });
        }
      } catch (e) {
        self.postMessage({
          type: "state_save_error",
          slot: msg.slot ?? 0,
          error: String(e?.message || e),
        });
      }
    } else {
      self.postMessage({
        type: "state_save_error",
        slot: msg.slot ?? 0,
        error: "No active game session",
      });
    }
  } else if (msg.type === "load_state") {
    if (session && msg.bytes) {
      try {
        session.loadState(msg.bytes);
        emitFrame(true);
        self.postMessage({ type: "state_loaded", slot: msg.slot ?? 0, ok: true });
      } catch (e) {
        self.postMessage({
          type: "state_loaded",
          slot: msg.slot ?? 0,
          ok: false,
          error: String(e?.message || e),
        });
      }
    } else {
      self.postMessage({
        type: "state_loaded",
        slot: msg.slot ?? 0,
        ok: false,
        error: "No active game session",
      });
    }
  } else if (msg.type === "insert_disc") {
    if (session) {
      try {
        const { source } = msg;
        if (session.readsFiles) session.insertDiscFiles(readerOf(source), source.name);
        else if (source.bytes) session.insertDisc(source.bytes);
        else throw new Error("This core does not support streamed disc swaps");
        self.postMessage({ type: "disc", name: source.name });
      } catch (e) {
        self.postMessage({ type: "disc", error: String(e?.message || e) });
      }
    }
  } else if (msg.type === "set_setting") {
    if (session) {
      try {
        const res = session.set(msg.setting, msg.value);
        self.postMessage({
          type: "setting_applied",
          setting: msg.setting,
          value: msg.value,
          waits: Boolean(res?.waits),
        });
      } catch (e) {
        self.postMessage({
          type: "setting_applied",
          setting: msg.setting,
          error: String(e?.message || e),
        });
      }
    }
  } else if (msg.type === "reset") {
    if (session) {
      try {
        const res = session.reset(Boolean(msg.hard));
        self.postMessage({ type: "reset_done", how: res?.how || (msg.hard ? "power" : "button") });
      } catch (e) {
        self.postMessage({ type: "error", message: `Reset failed: ${e?.message || e}` });
      }
    }
  } else if (msg.type === "stop") {
    stop();
  }
};
