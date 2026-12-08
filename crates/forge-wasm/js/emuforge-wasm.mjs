// Zero-dependency JavaScript client for emuforge WebAssembly cores (interface 0.1, MPL-2.0).
// Works in browsers, Web Workers, Node, Deno and Bun with no bundler or Emscripten runtime.

const INTERFACE = 1;
const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** Error returned by an emuforge core (`code` matches guides/frontends.md). */
export class EmuforgeError extends Error {
  constructor(code, text) {
    super(text || code);
    this.name = "EmuforgeError";
    this.code = code || "failed";
  }
}

/**
 * Loads an emuforge `.wasm` core from a URL, `Response`, `ArrayBuffer`, `Uint8Array`,
 * or precompiled `WebAssembly.Module`.
 */
export async function loadCore(source) {
  let instance;
  if (source instanceof WebAssembly.Module) {
    instance = await WebAssembly.instantiate(source, {});
  } else if (typeof source === "string" || source instanceof URL) {
    const resp = await fetch(source);
    if (!resp.ok) {
      throw new EmuforgeError("failed", `failed to fetch ${source}: HTTP ${resp.status}`);
    }
    if (typeof WebAssembly.instantiateStreaming === "function") {
      try {
        ({ instance } = await WebAssembly.instantiateStreaming(resp.clone(), {}));
      } catch {
        const bytes = await resp.arrayBuffer();
        ({ instance } = await WebAssembly.instantiate(bytes, {}));
      }
    } else {
      const bytes = await resp.arrayBuffer();
      ({ instance } = await WebAssembly.instantiate(bytes, {}));
    }
  } else if (typeof Response !== "undefined" && source instanceof Response) {
    if (typeof WebAssembly.instantiateStreaming === "function") {
      try {
        ({ instance } = await WebAssembly.instantiateStreaming(source.clone(), {}));
      } catch {
        ({ instance } = await WebAssembly.instantiate(await source.arrayBuffer(), {}));
      }
    } else {
      ({ instance } = await WebAssembly.instantiate(await source.arrayBuffer(), {}));
    }
  } else if (source instanceof ArrayBuffer || ArrayBuffer.isView(source)) {
    ({ instance } = await WebAssembly.instantiate(source, {}));
  } else {
    throw new EmuforgeError("bad_request", "source must be a URL, Response, BufferSource, or WebAssembly.Module");
  }

  return new Core(instance.exports);
}

/** One loaded emuforge WebAssembly core. Can open one or more independent sessions. */
export class Core {
  constructor(exports) {
    this._w = exports;
    const ver = exports.emuforge_interface();
    if (ver !== INTERFACE) {
      throw new EmuforgeError(
        "not_supported",
        `core interface 0x${ver.toString(16)} does not match client 0x${INTERFACE.toString(16)}`,
      );
    }
    const ptr = exports.emuforge_hello_ptr();
    const len = exports.emuforge_hello_len();
    this.hello = JSON.parse(decoder.decode(new Uint8Array(exports.memory.buffer, ptr, len)));
  }

  /** Underlying Wasm linear memory (`WebAssembly.Memory`). */
  get memory() {
    return this._w.memory;
  }

  /** Sets local wall-clock seconds since 1970-01-01 00:00:00 (without timezone) for RTC games. */
  setTime(seconds) {
    this._w.emuforge_set_time(BigInt(Math.max(0, Math.floor(seconds))));
  }

  /**
   * Opens a game from ROM bytes (`Uint8Array` or `ArrayBuffer`).
   * Pass `{ name, settings, time }` optionally.
   */
  open(rom, options = {}) {
    const w = this._w;
    const romBytes = rom instanceof Uint8Array ? rom : new Uint8Array(rom);
    const nameBytes = encoder.encode(options.name || "game");
    const settingsBytes = options.settings
      ? encoder.encode(JSON.stringify(options.settings))
      : new Uint8Array(0);

    if (options.time !== undefined) {
      this.setTime(options.time);
    } else {
      const now = new Date();
      const localSecs = Math.floor((now.getTime() - now.getTimezoneOffset() * 60_000) / 1000);
      this.setTime(localSecs);
    }

    let romPtr = 0;
    let namePtr = 0;
    let setPtr = 0;
    let handle = 0;
    try {
      romPtr = this._writeTemp(romBytes);
      namePtr = this._writeTemp(nameBytes);
      setPtr = this._writeTemp(settingsBytes);
      handle = w.emuforge_open(
        romPtr,
        romBytes.length,
        namePtr,
        nameBytes.length,
        setPtr,
        settingsBytes.length,
      );
    } finally {
      this._freeTemp(setPtr, settingsBytes.length);
      this._freeTemp(namePtr, nameBytes.length);
      this._freeTemp(romPtr, romBytes.length);
    }

    if (!handle) {
      throw this._readLastError();
    }
    return new Session(this, handle);
  }

  _writeTemp(bytes) {
    if (bytes.length === 0) return 0;
    const ptr = this._w.emuforge_alloc(bytes.length);
    if (!ptr) throw new EmuforgeError("failed", "Wasm allocation failed");
    new Uint8Array(this._w.memory.buffer, ptr, bytes.length).set(bytes);
    return ptr;
  }

  _freeTemp(ptr, len) {
    if (ptr && len > 0) this._w.emuforge_dealloc(ptr, len);
  }

  _readLastError() {
    const ptr = this._w.emuforge_last_error_ptr();
    const len = this._w.emuforge_last_error_len();
    if (!len) return new EmuforgeError("failed", "unknown core error");
    try {
      const parsed = JSON.parse(decoder.decode(new Uint8Array(this._w.memory.buffer, ptr, len)));
      return new EmuforgeError(parsed.code, parsed.text);
    } catch {
      return new EmuforgeError("failed", decoder.decode(new Uint8Array(this._w.memory.buffer, ptr, len)));
    }
  }
}

/** One running game session inside an emuforge Wasm core. */
export class Session {
  constructor(core, handle) {
    this._core = core;
    this._w = core._w;
    this._h = handle;
  }

  _alive() {
    if (!this._h) throw new EmuforgeError("no_game", "session is closed");
    return this._h;
  }

  /** Closes the session and releases its memory inside the Wasm module. */
  close() {
    if (this._h) {
      this._w.emuforge_close(this._h);
      this._h = 0;
    }
  }

  /** Sets player `0..3` button bitmask (in `core.hello.buttons` order) and up to 4 axes (`-32767..32767`). */
  setInput(player, buttons, axes = [0, 0, 0, 0]) {
    const h = this._alive();
    this._w.emuforge_set_input(
      h,
      player | 0,
      buttons >>> 0,
      (axes[0] || 0) | 0,
      (axes[1] || 0) | 0,
      (axes[2] || 0) | 0,
      (axes[3] || 0) | 0,
    );
  }

  /** Sets mouse / light-gun / paddle pointer in picture pixels (`dot = [x, y]` or `null`). */
  setPointer(dot, buttons = [false, false]) {
    const h = this._alive();
    const valid = dot ? 1 : 0;
    const x = dot ? dot[0] | 0 : 0;
    const y = dot ? dot[1] | 0 : 0;
    this._w.emuforge_set_pointer(h, valid, x, y, buttons[0] ? 1 : 0, buttons[1] ? 1 : 0);
  }

  /** Tells the core which players are plugged in (bit `n` for player `n + 1`). */
  plug(playersMask) {
    this._w.emuforge_plug(this._alive(), playersMask >>> 0);
  }

  /** Runs one frame. Throws `EmuforgeError` if the game stops with an error. */
  step() {
    const rc = this._w.emuforge_step(this._alive());
    if (rc !== 0) throw this._core._readLastError();
  }

  /** Latest RGBA8888 frame view in Wasm linear memory (valid until the next call that grows memory). */
  picture() {
    const h = this._alive();
    const width = this._w.emuforge_picture_width(h);
    const height = this._w.emuforge_picture_height(h);
    const ptr = this._w.emuforge_picture_ptr(h);
    const rgba = new Uint8ClampedArray(this._w.memory.buffer, ptr, width * height * 4);
    return { width, height, rgba };
  }

  /** Latest interleaved stereo `Int16Array` audio view (`frames` stereo pairs at `rate` Hz). */
  sound() {
    const h = this._alive();
    const frames = this._w.emuforge_sound_frames(h);
    const rate = this._w.emuforge_sound_rate(h);
    const ptr = this._w.emuforge_sound_ptr(h);
    const pcm = new Int16Array(this._w.memory.buffer, ptr, frames * 2);
    return { frames, rate, pcm };
  }

  /** Display aspect ratio (`width / height`). */
  aspect() {
    return this._w.emuforge_aspect(this._alive());
  }

  /** Exact console frame rate in Hz. */
  frameRate() {
    return this._w.emuforge_frame_rate(this._alive());
  }

  /** Captures a savestate and returns a standalone `Uint8Array` copy. */
  saveState() {
    const h = this._alive();
    const len = this._w.emuforge_save(h);
    if (!len) throw this._core._readLastError();
    const ptr = this._w.emuforge_save_ptr(h);
    return new Uint8Array(this._w.memory.buffer, ptr, len).slice();
  }

  /** Restores a savestate previously returned by `saveState()`. */
  loadState(bytes) {
    const h = this._alive();
    const data = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const ptr = this._core._writeTemp(data);
    let rc = -1;
    try {
      rc = this._w.emuforge_load(h, ptr, data.length);
    } finally {
      this._core._freeTemp(ptr, data.length);
    }
    if (rc !== 0) throw this._core._readLastError();
  }

  /** Returns a copy of battery-backed save RAM, or `null` if the game has none. */
  saveData() {
    const h = this._alive();
    const len = this._w.emuforge_save_data_len(h);
    if (!len) return null;
    const ptr = this._w.emuforge_save_data_ptr(h);
    return new Uint8Array(this._w.memory.buffer, ptr, len).slice();
  }

  /** Loads battery-backed save RAM into the game. Returns `true` if accepted. */
  loadSaveData(bytes) {
    const h = this._alive();
    const data = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const ptr = this._core._writeTemp(data);
    try {
      return this._w.emuforge_load_save_data(h, ptr, data.length) === 0;
    } finally {
      this._core._freeTemp(ptr, data.length);
    }
  }

  /** Returns `true` if battery-backed save RAM changed since the last check or load. */
  saveDataDirty() {
    return this._w.emuforge_save_data_dirty(this._alive()) !== 0;
  }

  /** Sends one emuforge JSON control message (`{ call: ... }`) and returns the `ok` payload. */
  call(message) {
    const h = this._alive();
    const req = encoder.encode(typeof message === "string" ? message : JSON.stringify(message));
    const ptr = this._core._writeTemp(req);
    let len = 0;
    try {
      len = this._w.emuforge_call(h, ptr, req.length);
    } finally {
      this._core._freeTemp(ptr, req.length);
    }
    const outPtr = this._w.emuforge_call_ptr(h);
    const parsed = JSON.parse(decoder.decode(new Uint8Array(this._w.memory.buffer, outPtr, len)));
    if (parsed.error) {
      throw new EmuforgeError(parsed.error.code, parsed.error.text);
    }
    return parsed.ok;
  }

  /** Pops the next queued event JSON object, or `null` when none remain. */
  nextEvent() {
    const h = this._alive();
    const len = this._w.emuforge_next_event(h);
    if (!len) return null;
    const ptr = this._w.emuforge_event_ptr(h);
    return JSON.parse(decoder.decode(new Uint8Array(this._w.memory.buffer, ptr, len)));
  }

  /** Pops and returns all queued events. */
  drainEvents() {
    const events = [];
    let ev;
    while ((ev = this.nextEvent()) !== null) events.push(ev);
    return events;
  }

  // Convenience wrappers over `call(...)`
  info() { return this.call({ call: "info" }); }
  settings() { return this.call({ call: "settings" }); }
  set(setting, value) { return this.call({ call: "set", setting, value }); }
  reset(hard = false) { return this.call({ call: "reset", hard }); }
  memory() { return this.call({ call: "memory" }); }
  readMemory(region, address, length) {
    return this.call({ call: "read_memory", region, address, length });
  }
  writeMemory(region, address, dataHex) {
    return this.call({ call: "write_memory", region, address, data: dataHex });
  }
}
