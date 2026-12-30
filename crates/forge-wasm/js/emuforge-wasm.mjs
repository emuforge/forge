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

// (module (import "e" "r" (func (param i32 f64 i32 i32) (result i32))) (export "r" (func 0)))
const PASS_ON = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x09, 0x01, 0x60, 0x04, 0x7f, 0x7c, 0x7f, 0x7f,
  0x01, 0x7f, 0x02, 0x07, 0x01, 0x01, 0x65, 0x01, 0x72, 0x00, 0x00, 0x07, 0x05, 0x01, 0x01, 0x72, 0x00, 0x00,
]);

const BLOCK = 256 * 1024;

/**
 * Files that a core reads as it needs them, for `Core.openFiles()`. Each is
 * `{ name, size, url }`, read over HTTP in ranges, or `{ name, bytes }`.
 *
 * Blocks are kept in memory, up to `most` bytes, and those after a read are fetched ahead. Only a
 * block that is not there yet makes the core wait, with a synchronous request: that works in a
 * worker, and nowhere else.
 */
export class FileReader {
  constructor(files, { most = 192 << 20, ahead = 8, onWait, onWaitStart, onWaitEnd } = {}) {
    this._files = new Map(files.map((f) => [f.name, { ...f, size: f.bytes ? f.bytes.byteLength : f.size }]));
    this._blocks = new Map();
    this._coming = new Map();
    this._most = Math.max(16, Math.floor(most / BLOCK));
    this._ahead = ahead;
    this._last = new Map();
    this._onWait = onWait;
    this._onWaitStart = onWaitStart;
    this._onWaitEnd = onWaitEnd;
  }

  list() {
    return [...this._files.values()].map(({ name, size }) => ({ name, size }));
  }

  /** Reads exactly `into.length` bytes from `offset` on. `false` when it cannot. */
  read(name, offset, into) {
    const file = this._files.get(name);
    if (!file || offset + into.length > file.size) return false;
    if (file.bytes) {
      into.set(new Uint8Array(file.bytes.buffer || file.bytes, (file.bytes.byteOffset || 0) + offset, into.length));
      return true;
    }
    const first = Math.floor(offset / BLOCK);
    const last = Math.floor((offset + Math.max(into.length, 1) - 1) / BLOCK);
    for (let block = first; block <= last; block++) {
      const data = this._block(file, block);
      const start = block * BLOCK;
      const from = Math.max(offset, start);
      const to = Math.min(offset + into.length, start + data.length);
      into.set(data.subarray(from - start, to - start), from - offset);
    }
    const before = this._last.get(name);
    this._last.set(name, last);
    if (last !== before) this._fetchAhead(file, last, before === undefined || last === before + 1);
    return true;
  }

  _block(file, block) {
    const key = `${file.name}:${block}`;
    let data = this._blocks.get(key);
    if (data) {
      // The ones that were read last stay longest.
      this._blocks.delete(key);
      this._blocks.set(key, data);
      return data;
    }
    const started = performance.now();
    const start = block * BLOCK;
    const end = Math.min(file.size, start + BLOCK) - 1;
    this._onWaitStart?.(file.name, start);
    try {
      for (let attempt = 0; ; attempt++) {
        try {
          const request = new XMLHttpRequest();
          request.open("GET", file.url, false);
          request.responseType = "arraybuffer";
          request.setRequestHeader("Range", `bytes=${start}-${end}`);
          request.send();
          if (request.status !== 206 && !(request.status === 200 && start === 0)) throw new Error(`HTTP ${request.status}`);
          data = new Uint8Array(request.response);
          if (data.length < end - start + 1) throw new Error("it did not come whole");
          break;
        } catch (e) {
          if (attempt >= 4) throw e;
          const until = performance.now() + (250 << attempt);
          while (performance.now() < until);
        }
      }
    } finally {
      this._onWaitEnd?.(performance.now() - started);
    }
    this._onWait?.(performance.now() - started);
    this._keep(key, data);
    return data;
  }

  _keep(key, data) {
    this._blocks.set(key, data);
    while (this._blocks.size > this._most) this._blocks.delete(this._blocks.keys().next().value);
  }

  // Two requests at a time, of a megabyte each: reading on takes more than reading here and there.
  _fetchAhead(file, after, on) {
    const last = Math.min(Math.ceil(file.size / BLOCK) - 1, after + (on ? this._ahead : 2));
    let block = after + 1;
    while (block <= last && this._coming.size < 8) {
      const has = (b) => this._blocks.has(`${file.name}:${b}`) || this._coming.has(`${file.name}:${b}`);
      if (has(block)) {
        block++;
        continue;
      }
      let count = 1;
      while (count < 4 && block + count <= last && !has(block + count)) count++;
      this._fetch(file, block, count);
      block += count;
    }
  }

  async _fetch(file, block, count) {
    const keys = Array.from({ length: count }, (_, i) => `${file.name}:${block + i}`);
    for (const key of keys) this._coming.set(key, true);
    try {
      const end = Math.min(file.size, (block + count) * BLOCK) - 1;
      const answer = await fetch(file.url, { headers: { Range: `bytes=${block * BLOCK}-${end}` } });
      if (answer.status !== 206) return;
      const data = new Uint8Array(await answer.arrayBuffer());
      keys.forEach((key, i) => {
        if (!this._blocks.has(key)) this._keep(key, data.slice(i * BLOCK, (i + 1) * BLOCK));
      });
    } catch {
      // The read that needs it asks again.
    } finally {
      for (const key of keys) this._coming.delete(key);
    }
  }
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
   * Mounts a named companion file (MSU-1 `.msu`/`.pcm`, MD+, HDNes pack file, `.pal`, `.ovr`)
   * in Wasm memory for subsequent `open()` calls.
   */
  mountFile(name, data) {
    const w = this._w;
    if (typeof w.emuforge_mount_file !== "function") return;
    const nameBytes = encoder.encode(String(name));
    const dataBytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    let namePtr = 0;
    let dataPtr = 0;
    try {
      namePtr = this._writeTemp(nameBytes);
      dataPtr = this._writeTemp(dataBytes);
      w.emuforge_mount_file(namePtr, nameBytes.length, dataPtr, dataBytes.length);
    } finally {
      this._freeTemp(dataPtr, dataBytes.length);
      this._freeTemp(namePtr, nameBytes.length);
    }
  }

  /** Clears all companion files previously mounted with `mountFile()`. */
  clearMounts() {
    if (typeof this._w.emuforge_clear_mounts === "function") {
      this._w.emuforge_clear_mounts();
    }
  }

  /**
   * Opens a game from ROM bytes (`Uint8Array` or `ArrayBuffer`).
   * Pass `{ name, settings, time, files }` optionally (`files` is a map of companion filenames to bytes).
   */
  open(rom, options = {}) {
    if (options.files) {
      this.clearMounts();
      for (const [fname, fdata] of Object.entries(options.files)) {
        this.mountFile(fname, fdata);
      }
    }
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
    const session = new Session(this, handle);
    if (options.viewport) {
      session.setViewport(options.viewport[0], options.viewport[1]);
    }
    if (options.gpuFormats) {
      session.setGpuFormats(options.gpuFormats);
    }
    return session;
  }

  /** Whether `openFiles()` can be used: a core built before it only opens bytes. */
  get readsFiles() {
    const w = this._w;
    return typeof w.emuforge_open_files === "function" && w.__indirect_function_table instanceof WebAssembly.Table;
  }

  /**
   * Opens a game from files that are read as they are needed, such as a disc with its tracks.
   * `name` is the game's own file in `files` (see `FileReader`). Options are as for `open()`.
   * A read waits until the bytes are there, so this belongs in a worker.
   */
  openFiles(files, name, options = {}) {
    if (!this.readsFiles) {
      throw new EmuforgeError("not_supported", "this build of the core cannot read files as it needs them");
    }
    if (options.files) {
      this.clearMounts();
      for (const [fname, fdata] of Object.entries(options.files)) this.mountFile(fname, fdata);
    }
    const now = new Date();
    this.setTime(options.time ?? Math.floor((now.getTime() - now.getTimezoneOffset() * 60_000) / 1000));
    const settings = options.settings ? encoder.encode(JSON.stringify(options.settings)) : new Uint8Array(0);
    const handle = this._withFiles(files, name, (...args) => {
      const ptr = this._writeTemp(settings);
      try {
        return this._w.emuforge_open_files(...args, ptr, settings.length);
      } finally {
        this._freeTemp(ptr, settings.length);
      }
    });
    if (!handle) throw this._readLastError();
    const session = new Session(this, handle);
    if (options.viewport) {
      session.setViewport(options.viewport[0], options.viewport[1]);
    }
    if (options.gpuFormats) {
      session.setGpuFormats(options.gpuFormats);
    }
    return session;
  }

  // Gives `call` the files' list, the reader's place in the function table, and the game's name.
  _withFiles(files, name, call) {
    const about = encoder.encode(JSON.stringify(this._number(files)));
    const nameBytes = encoder.encode(name);
    const aboutPtr = this._writeTemp(about);
    const namePtr = this._writeTemp(nameBytes);
    try {
      return call(aboutPtr, about.length, this._readerPlace(), namePtr, nameBytes.length);
    } finally {
      this._freeTemp(namePtr, nameBytes.length);
      this._freeTemp(aboutPtr, about.length);
    }
  }

  _number(files) {
    this._files ||= [];
    return files.list().map(({ name, size }) => {
      this._files.push((offset, into) => files.read(name, offset, into));
      return { name, size, file: this._files.length - 1 };
    });
  }

  // A function of JavaScript's can only be in the table as a module's: a small one passes it on.
  _readerPlace() {
    if (this._reader === undefined) {
      const read = (file, offset, to, count) => {
        try {
          const into = new Uint8Array(this._w.memory.buffer, to >>> 0, count >>> 0);
          return this._files[file](offset, into) === false ? -1 : 0;
        } catch (e) {
          console.warn(`reading the game: ${e.message || e}`);
          return -1;
        }
      };
      const { exports } = new WebAssembly.Instance(new WebAssembly.Module(PASS_ON), { e: { r: read } });
      const table = this._w.__indirect_function_table;
      this._reader = table.grow(1);
      table.set(this._reader, exports.r);
    }
    return this._reader;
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

  /** How far player `0..3` presses the two triggers, from 0 to 1, for a game that reads that. */
  setTriggers(player, [left = 0, right = 0]) {
    const far = (value) => Math.round(Math.min(Math.max(value, 0), 1) * 255);
    // Cores from before 0.3 do not have it.
    this._w.emuforge_set_triggers?.(this._alive(), player | 0, far(left), far(right));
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

  /** Whether this core build supports host-rendered binary GPU command packets. */
  get supportsGpuPackets() {
    return typeof this._w.emuforge_set_gpu_formats === "function";
  }

  /**
   * Declares which 4-character GPU command-packet formats (e.g. `["VEC1"]`) the host can render.
   * Pass `[]` to disable GPU packets and return to CPU RGBA8888 pixels.
   */
  setGpuFormats(formats = []) {
    const h = this._alive();
    if (typeof this._w.emuforge_set_gpu_formats !== "function") return;
    const list = Array.isArray(formats) ? formats : [];
    const raw = new Uint8Array(list.length * 4);
    for (let i = 0; i < list.length; i++) {
      const tag = String(list[i]);
      if (tag.length !== 4) {
        throw new EmuforgeError("bad_request", `GPU format tag "${tag}" must be 4 ASCII characters`);
      }
      for (let j = 0; j < 4; j++) {
        raw[i * 4 + j] = tag.charCodeAt(j) & 0xff;
      }
    }
    const ptr = this._core._writeTemp(raw);
    let rc = 0;
    try {
      rc = this._w.emuforge_set_gpu_formats(h, ptr, list.length);
    } finally {
      this._core._freeTemp(ptr, raw.length);
    }
    if (rc !== 0) throw this._core._readLastError();
  }

  /** Sets the host's physical viewport dimensions `(width, height)` for GPU-scaled cores. */
  setViewport(width, height) {
    const h = this._alive();
    this._w.emuforge_set_viewport?.(h, Math.max(0, width | 0) >>> 0, Math.max(0, height | 0) >>> 0);
  }

  /**
   * Latest binary GPU command packet (`{ format, width, height, bytes }` as a zero-copy view
   * into Wasm linear memory), or `null` when the latest frame produced CPU RGBA8888 pixels.
   */
  gpuPacket() {
    const h = this._alive();
    if (typeof this._w.emuforge_gpu_packet_format !== "function") return null;
    const tag = this._w.emuforge_gpu_packet_format(h) >>> 0;
    if (!tag) return null;
    const len = this._w.emuforge_gpu_packet_len(h) >>> 0;
    const ptr = this._w.emuforge_gpu_packet_ptr(h) >>> 0;
    const format = String.fromCharCode(
      tag & 0xff,
      (tag >>> 8) & 0xff,
      (tag >>> 16) & 0xff,
      (tag >>> 24) & 0xff,
    );
    const width = this._w.emuforge_picture_width(h);
    const height = this._w.emuforge_picture_height(h);
    const bytes = len > 0 ? new Uint8Array(this._w.memory.buffer, ptr, len) : new Uint8Array(0);
    return { format, width, height, bytes };
  }

  /**
   * Delivers an optional asynchronous binary feedback payload from a host GPU renderer (such as
   * a 1x downsampled framebuffer readback for CPU-readback effects) back to the Wasm core.
   */
  gpuFeedback(format, bytes) {
    if (!this._h || typeof this._w.emuforge_gpu_feedback !== "function") return;
    const tag = String(format);
    if (tag.length !== 4) return;
    const src = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    if (src.byteLength === 0) return;
    const fmt =
      (tag.charCodeAt(0) & 0xff) |
      ((tag.charCodeAt(1) & 0xff) << 8) |
      ((tag.charCodeAt(2) & 0xff) << 16) |
      ((tag.charCodeAt(3) & 0xff) << 24);
    const ptr = this._core._writeTemp(src);
    try {
      this._w.emuforge_gpu_feedback(this._h, fmt >>> 0, ptr, src.byteLength);
    } finally {
      this._core._freeTemp(ptr, src.byteLength);
    }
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

  /** Returns a copy of per-port memory card / Controller Pak data (`port` in `0..3`), or `null`. */
  card(port) {
    const h = this._alive();
    if (!this._w.emuforge_card_len) return null;
    const p = port >>> 0;
    const len = this._w.emuforge_card_len(h, p);
    if (!len) return null;
    const ptr = this._w.emuforge_card_ptr(h, p);
    return new Uint8Array(this._w.memory.buffer, ptr, len).slice();
  }

  /** Loads per-port memory card / Controller Pak data (`port` in `0..3`). Returns `true` if accepted. */
  loadCard(port, bytes) {
    const h = this._alive();
    if (!this._w.emuforge_load_card) return false;
    const data = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const ptr = this._core._writeTemp(data);
    try {
      return this._w.emuforge_load_card(h, port >>> 0, ptr, data.length) === 0;
    } finally {
      this._core._freeTemp(ptr, data.length);
    }
  }

  /** Returns `true` if `port`'s memory card / Controller Pak changed since the last check or load. */
  cardDirty(port) {
    const h = this._alive();
    if (!this._w.emuforge_card_dirty) return false;
    return this._w.emuforge_card_dirty(h, port >>> 0) !== 0;
  }

  /** Puts another disc in while the game runs: the bytes of a `.chd`. */
  insertDisc(bytes) {
    const h = this._alive();
    if (!this._w.emuforge_insert_disc) {
      throw new EmuforgeError("not_supported", "this core does not change discs");
    }
    const data = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const ptr = this._core._writeTemp(data);
    try {
      if (this._w.emuforge_insert_disc(h, ptr, data.length) !== 0) {
        throw this._core._readLastError();
      }
    } finally {
      this._core._freeTemp(ptr, data.length);
    }
  }

  /** Whether `insertDiscFiles()` can be used. */
  get readsFiles() {
    return this._core.readsFiles;
  }

  /** Puts another disc in, from files as for `Core.openFiles()`. */
  insertDiscFiles(files, name) {
    const h = this._alive();
    if (!this._core.readsFiles) {
      throw new EmuforgeError("not_supported", "this build of the core cannot read files as it needs them");
    }
    const done = this._core._withFiles(files, name, (...args) => this._w.emuforge_insert_disc_files(h, ...args));
    if (done !== 0) throw this._core._readLastError();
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

// Standard W3C Gamepad button indices keyed by emuforge `hello.buttons[i].pad`.
const PAD_BUTTON_INDEX = {
  south: 0,
  east: 1,
  west: 2,
  north: 3,
  l1: 4,
  r1: 5,
  l2: 6,
  r2: 7,
  select: 8,
  start: 9,
  l3: 10,
  r3: 11,
  up: 12,
  down: 13,
  left: 14,
  right: 15,
};

function buttonPressed(buttons, idx) {
  const b = buttons && buttons[idx];
  return !!(b && (b.pressed || b.value > 0.5));
}

function axisToI16(v) {
  if (!Number.isFinite(v)) return 0;
  const clamped = Math.max(-1, Math.min(1, v));
  return (Math.sign(clamped) * Math.round(Math.abs(clamped) * 32767)) | 0;
}

/**
 * Maps browser W3C Gamepad state onto a core's button bitmask and 4 analog axes
 * (`-32767..=32767`, up and right positive), using `hello.buttons` so one front end
 * drives every emuforge core without per-console tables.
 *
 * By default (`options.player === undefined`), all connected gamepads are ORed together
 * so a phantom HID device in slot 0 never masks a real controller in slot 1+. Pass
 * `{ player: 0..3 }` to select the Nth connected gamepad.
 */
export function mapGamepad(hello, gamepads, options = {}) {
  const defs = Array.isArray(hello) ? hello : (hello && hello.buttons) || [];
  let rawPads = gamepads;
  if (rawPads === undefined) {
    try {
      rawPads = typeof navigator !== "undefined" && navigator.getGamepads
        ? navigator.getGamepads()
        : [];
    } catch {
      rawPads = [];
    }
  }

  const connected = [];
  if (rawPads) {
    for (let i = 0; i < rawPads.length; i++) {
      const gp = rawPads[i];
      if (gp && gp.connected !== false) connected.push(gp);
    }
  }

  const selected = typeof options.player === "number"
    ? (connected[options.player] ? [connected[options.player]] : [])
    : connected;

  const deadzone = typeof options.deadzone === "number" ? options.deadzone : 0.4;
  const hasL2 = defs.some((b) => b && b.pad === "l2");
  const hasR2 = defs.some((b) => b && b.pad === "r2");

  let buttons = 0;
  const axes = [0, 0, 0, 0];

  for (const gp of selected) {
    const b = gp.buttons || [];
    const ax = gp.axes || [];

    // Collect directional state from standard D-pad buttons, left stick, Linux evdev
    // hat axes (6/7), and non-standard DirectInput POV hat (axis 9).
    let up = buttonPressed(b, 12) || (ax[1] !== undefined && ax[1] < -deadzone) || (ax[7] !== undefined && ax[7] < -deadzone);
    let down = buttonPressed(b, 13) || (ax[1] !== undefined && ax[1] > deadzone) || (ax[7] !== undefined && ax[7] > deadzone);
    let left = buttonPressed(b, 14) || (ax[0] !== undefined && ax[0] < -deadzone) || (ax[6] !== undefined && ax[6] < -deadzone);
    let right = buttonPressed(b, 15) || (ax[0] !== undefined && ax[0] > deadzone) || (ax[6] !== undefined && ax[6] > deadzone);

    if (gp.mapping !== "standard" && ax.length > 9 && ax[9] >= -1.05 && ax[9] <= 1.05) {
      const pov = ax[9];
      if (pov < -0.6 || pov > 0.85) up = true;
      if (pov > -0.25 && pov < 0.55) down = true;
      if (pov > 0.3 && pov <= 1.05) left = true;
      if (pov > -0.85 && pov < -0.05) right = true;
    }

    for (let i = 0; i < defs.length && i < 32; i++) {
      const pad = defs[i] && defs[i].pad;
      if (!pad) continue;
      let hit = false;
      if (pad === "up") hit = up;
      else if (pad === "down") hit = down;
      else if (pad === "left") hit = left;
      else if (pad === "right") hit = right;
      else if (pad === "right_up") hit = ax[3] !== undefined && ax[3] < -deadzone;
      else if (pad === "right_down") hit = ax[3] !== undefined && ax[3] > deadzone;
      else if (pad === "right_left") hit = ax[2] !== undefined && ax[2] < -deadzone;
      else if (pad === "right_right") hit = ax[2] !== undefined && ax[2] > deadzone;
      else if (pad === "l1") hit = buttonPressed(b, 4) || (!hasL2 && buttonPressed(b, 6));
      else if (pad === "r1") hit = buttonPressed(b, 5) || (!hasR2 && buttonPressed(b, 7));
      else if (pad in PAD_BUTTON_INDEX) hit = buttonPressed(b, PAD_BUTTON_INDEX[pad]);
      if (hit) buttons |= (1 << i);
    }

    // Standard axes: [lx, -ly, rx, -ry] (emuforge uses right & up positive).
    if (ax.length >= 2) {
      const lx = axisToI16(ax[0]);
      const ly = axisToI16(-ax[1]);
      if (Math.abs(lx) > Math.abs(axes[0])) axes[0] = lx;
      if (Math.abs(ly) > Math.abs(axes[1])) axes[1] = ly;
    }
    if (ax.length >= 4) {
      const rx = axisToI16(ax[2]);
      const ry = axisToI16(-ax[3]);
      if (Math.abs(rx) > Math.abs(axes[2])) axes[2] = rx;
      if (Math.abs(ry) > Math.abs(axes[3])) axes[3] = ry;
    }
  }

  return { buttons: buttons >>> 0, axes };
}

const AUDIO_RING_CAP = 32768;
const AUDIO_RING_MASK = AUDIO_RING_CAP - 1;

const AUDIO_WORKLET_SOURCE = `
class EmuforgeAudioProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const cfg = (options && options.processorOptions) || {};
    this.CAP = ${AUDIO_RING_CAP};
    this.MASK = ${AUDIO_RING_MASK};
    this.targetSec = (cfg.targetMs || 60) / 1000;
    this.primeSec = (cfg.primeMs || 32) / 1000;
    this.maxRateAdjust = cfg.maxRateAdjust ?? 0.006;
    this.L = new Float32Array(this.CAP);
    this.R = new Float32Array(this.CAP);
    this.writeIdx = 0;
    this.readIdx = 0;
    this.phase = 0;
    this.smoothErr = 0;
    this.primed = false;
    this.srcRate = 48000;
    this.lastL = 0;
    this.lastR = 0;
    this.port.onmessage = (e) => {
      const d = e.data;
      if (d.type === "clear") {
        this.writeIdx = 0; this.readIdx = 0; this.phase = 0;
        this.smoothErr = 0; this.primed = false; this.lastL = 0; this.lastR = 0;
        return;
      }
      if (d.rate) this.srcRate = d.rate;
      const pcm = d.pcm;
      const frames = pcm.length >> 1;
      for (let i = 0; i < frames; i++) {
        const slot = this.writeIdx & this.MASK;
        this.L[slot] = pcm[i * 2];
        this.R[slot] = pcm[i * 2 + 1];
        this.writeIdx++;
      }
      const target = Math.max(256, Math.round(this.srcRate * this.targetSec));
      const maxBuffered = Math.min(
        this.CAP - 2048,
        Math.max(target * 3, Math.round(this.srcRate * 0.18)),
      );
      if (this.writeIdx - this.readIdx > maxBuffered) {
        this.readIdx = this.writeIdx - target;
        this.phase = 0;
        this.smoothErr = 0;
      }
    };
  }
  process(_inputs, outputs) {
    const out = outputs[0];
    if (!out || out.length < 2) return true;
    const outL = out[0], outR = out[1];
    const len = outL.length;
    const target = Math.max(256, Math.round(this.srcRate * this.targetSec));
    const prime = Math.max(128, Math.round(this.srcRate * this.primeSec));
    const avail = this.writeIdx - this.readIdx;
    if (!this.primed) {
      if (avail >= prime) this.primed = true;
      else { outL.fill(0); outR.fill(0); return true; }
    }
    const err = Math.max(-1, Math.min(1, (avail - target) / target));
    this.smoothErr += (err - this.smoothErr) * 0.015;
    const step = (this.srcRate / sampleRate) * (1 + this.smoothErr * this.maxRateAdjust);
    for (let i = 0; i < len; i++) {
      if (this.writeIdx - this.readIdx < 2) {
        this.lastL *= 0.985;
        this.lastR *= 0.985;
        outL[i] = this.lastL;
        outR[i] = this.lastR;
      } else {
        const i0 = this.readIdx & this.MASK;
        const i1 = (this.readIdx + 1) & this.MASK;
        const p = this.phase;
        const sL = this.L[i0] + (this.L[i1] - this.L[i0]) * p;
        const sR = this.R[i0] + (this.R[i1] - this.R[i0]) * p;
        this.lastL = sL; this.lastR = sR;
        outL[i] = sL; outR[i] = sR;
        const nextP = p + step;
        const adv = nextP | 0;
        this.readIdx += adv;
        this.phase = nextP - adv;
      }
    }
    return true;
  }
}
registerProcessor("emuforge-audio-processor", EmuforgeAudioProcessor);
`;

/**
 * Creates a continuous, ring-buffered WebAudio player for `session.sound()` using an
 * `AudioWorkletNode` with smooth dynamic rate control (absorbing console-vs-display clock
 * skew without clicks or drift), falling back automatically to `ScriptProcessorNode` in
 * non-secure contexts such as `file://`.
 */
export async function createAudioPlayer(audioCtx, options = {}) {
  const targetMs = options.targetMs ?? 60;
  const primeMs = options.primeMs ?? 32;
  const maxRateAdjust = options.maxRateAdjust ?? 0.006;

  const gain = audioCtx.createGain();
  gain.gain.value = options.volume ?? 1.0;
  gain.connect(options.destination || audioCtx.destination);

  let mode = "none";
  let workletNode = null;
  let scriptNode = null;

  const ring = {
    L: new Float32Array(AUDIO_RING_CAP),
    R: new Float32Array(AUDIO_RING_CAP),
    writeIdx: 0,
    readIdx: 0,
    phase: 0,
    smoothErr: 0,
    primed: false,
    srcRate: 48000,
    lastL: 0,
    lastR: 0,
  };

  if (audioCtx.audioWorklet && typeof AudioWorkletNode === "function") {
    let blobUrl = null;
    try {
      blobUrl = URL.createObjectURL(new Blob([AUDIO_WORKLET_SOURCE], { type: "application/javascript" }));
      await audioCtx.audioWorklet.addModule(blobUrl);
      workletNode = new AudioWorkletNode(audioCtx, "emuforge-audio-processor", {
        numberOfInputs: 0,
        numberOfOutputs: 1,
        outputChannelCount: [2],
        processorOptions: { targetMs, primeMs, maxRateAdjust },
      });
      workletNode.connect(gain);
      mode = "worklet";
    } catch {
      workletNode = null;
    } finally {
      if (blobUrl) URL.revokeObjectURL(blobUrl);
    }
  }

  if (mode === "none" && typeof audioCtx.createScriptProcessor === "function") {
    const targetSec = targetMs / 1000;
    const primeSec = primeMs / 1000;
    scriptNode = audioCtx.createScriptProcessor(1024, 0, 2);
    scriptNode.onaudioprocess = (ev) => {
      const outL = ev.outputBuffer.getChannelData(0);
      const outR = ev.outputBuffer.getChannelData(1);
      const len = outL.length;
      const target = Math.max(256, Math.round(ring.srcRate * targetSec));
      const prime = Math.max(128, Math.round(ring.srcRate * primeSec));
      const avail = ring.writeIdx - ring.readIdx;
      if (!ring.primed) {
        if (avail >= prime) ring.primed = true;
        else { outL.fill(0); outR.fill(0); return; }
      }
      const err = Math.max(-1, Math.min(1, (avail - target) / target));
      ring.smoothErr += (err - ring.smoothErr) * 0.03;
      const step = (ring.srcRate / audioCtx.sampleRate) * (1 + ring.smoothErr * maxRateAdjust);
      for (let i = 0; i < len; i++) {
        if (ring.writeIdx - ring.readIdx < 2) {
          ring.lastL *= 0.985;
          ring.lastR *= 0.985;
          outL[i] = ring.lastL;
          outR[i] = ring.lastR;
        } else {
          const i0 = ring.readIdx & AUDIO_RING_MASK;
          const i1 = (ring.readIdx + 1) & AUDIO_RING_MASK;
          const p = ring.phase;
          const sL = ring.L[i0] + (ring.L[i1] - ring.L[i0]) * p;
          const sR = ring.R[i0] + (ring.R[i1] - ring.R[i0]) * p;
          ring.lastL = sL; ring.lastR = sR;
          outL[i] = sL; outR[i] = sR;
          const nextP = p + step;
          const adv = nextP | 0;
          ring.readIdx += adv;
          ring.phase = nextP - adv;
        }
      }
    };
    scriptNode.connect(gain);
    mode = "script";
  }

  return {
    get mode() { return mode; },
    get gain() { return gain; },
    push(sound) {
      if (!sound || audioCtx.state !== "running" || sound.frames <= 0) return;
      const { frames, rate, pcm } = sound;
      const inv = 1 / 32768;
      if (mode === "worklet" && workletNode) {
        const f32 = new Float32Array(frames * 2);
        for (let i = 0; i < frames * 2; i++) f32[i] = pcm[i] * inv;
        workletNode.port.postMessage({ pcm: f32, rate }, [f32.buffer]);
      } else if (mode === "script") {
        ring.srcRate = rate;
        for (let i = 0; i < frames; i++) {
          const slot = ring.writeIdx & AUDIO_RING_MASK;
          ring.L[slot] = pcm[i * 2] * inv;
          ring.R[slot] = pcm[i * 2 + 1] * inv;
          ring.writeIdx++;
        }
        const target = Math.max(256, Math.round(rate * (targetMs / 1000)));
        const maxBuffered = Math.min(
          AUDIO_RING_CAP - 2048,
          Math.max(target * 3, Math.round(rate * 0.18)),
        );
        if (ring.writeIdx - ring.readIdx > maxBuffered) {
          ring.readIdx = ring.writeIdx - target;
          ring.phase = 0;
          ring.smoothErr = 0;
        }
      }
    },
    clear() {
      if (workletNode) workletNode.port.postMessage({ type: "clear" });
      ring.writeIdx = 0; ring.readIdx = 0; ring.phase = 0;
      ring.smoothErr = 0; ring.primed = false; ring.lastL = 0; ring.lastR = 0;
    },
    setVolume(volume) {
      gain.gain.value = Math.max(0, Math.min(1, volume));
    },
    resume() {
      return audioCtx.state === "suspended" ? audioCtx.resume() : Promise.resolve();
    },
    close() {
      if (workletNode) { workletNode.disconnect(); workletNode = null; }
      if (scriptNode) { scriptNode.disconnect(); scriptNode.onaudioprocess = null; scriptNode = null; }
      gain.disconnect();
      mode = "none";
    },
  };
}
