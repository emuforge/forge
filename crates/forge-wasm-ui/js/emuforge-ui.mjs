/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

/**
 * Zero-dependency ES module wrapper around `wasmemu-ui.wasm` (`forge-wasm-ui`).
 *
 * Drives the shared WebAssembly mini-frontend pause menu and per-system touch controls
 * (`forge_app::touch_controls`, including dynamic `cabemu` arcade panels, Overlay/Bezel
 * viewport fitting, dirty-rect `#touch-canvas` blitting, and 16-language UI).
 */

const enc = new TextEncoder();
const dec = new TextDecoder();

export const TOUCH_OPEN_MENU = 1 << 0;
export const TOUCH_INPUT_CHANGED = 1 << 1;
export const TOUCH_LAYOUT_CHANGED = 1 << 2;
export const TOUCH_DISABLED = 1 << 3;

export const MENU_BUTTON = Object.freeze({
  Up: 0,
  Down: 1,
  Left: 2,
  Right: 3,
  South: 4,
  East: 5,
  West: 6,
  North: 7,
  L1: 8,
  R1: 9,
  L2: 10,
  R2: 11,
  Start: 12,
  Select: 13,
});

/**
 * Instantiates `wasmemu-ui.wasm` from a URL, `Response`, or `ArrayBuffer`/`Uint8Array`.
 */
export async function loadWasmemuUi(source) {
  let instance;
  if (source instanceof Uint8Array || source instanceof ArrayBuffer) {
    const res = await WebAssembly.instantiate(source, {});
    instance = res.instance;
  } else {
    const resp = source instanceof Response ? source : await fetch(source);
    if (!resp.ok) {
      throw new Error(`wasmemu-ui: failed to fetch ${resp.url || String(source)} (HTTP ${resp.status})`);
    }
    if (typeof WebAssembly.instantiateStreaming === "function") {
      try {
        const res = await WebAssembly.instantiateStreaming(resp.clone(), {});
        instance = res.instance;
      } catch {
        const bytes = await resp.arrayBuffer();
        const res = await WebAssembly.instantiate(bytes, {});
        instance = res.instance;
      }
    } else {
      const bytes = await resp.arrayBuffer();
      const res = await WebAssembly.instantiate(bytes, {});
      instance = res.instance;
    }
  }

  const ex = instance.exports;
  const mem = () => new Uint8Array(ex.memory.buffer);

  function withBytes(bytes, fn) {
    if (!bytes || bytes.byteLength === 0) {
      return fn(0, 0);
    }
    const len = bytes.byteLength;
    const ptr = ex.ui_alloc(len);
    mem().set(bytes, ptr);
    try {
      return fn(ptr, len);
    } finally {
      ex.ui_dealloc(ptr, len);
    }
  }

  function withStr(str, fn) {
    return withBytes(enc.encode(String(str ?? "")), fn);
  }

  function readOutJson(len) {
    if (!len) return null;
    const ptr = ex.ui_out_ptr();
    const slice = mem().subarray(ptr, ptr + len);
    return JSON.parse(dec.decode(slice));
  }

  return {
    init(config = {}) {
      withStr(JSON.stringify(config), (p, l) => ex.ui_init(p, l));
    },
    setLocale(hints) {
      const raw = Array.isArray(hints) ? hints.join(",") : String(hints || "en");
      withStr(raw, (p, l) => ex.ui_set_locale(p, l));
    },
    setMetrics(w, h, scale = 1, touch = false, dark = true) {
      ex.ui_set_metrics(w | 0, h | 0, Number(scale) || 1, touch ? 1 : 0, dark ? 1 : 0);
    },
    openGame(hello, game = {}, settings = {}) {
      const hBytes = enc.encode(JSON.stringify(hello));
      const gBytes = enc.encode(JSON.stringify(game));
      const sBytes = enc.encode(JSON.stringify(settings));
      return withBytes(hBytes, (hp, hl) =>
        withBytes(gBytes, (gp, gl) =>
          withBytes(sBytes, (sp, sl) => ex.ui_open_game(hp, hl, gp, gl, sp, sl)),
        ),
      );
    },
    closeGame() {
      ex.ui_close_game();
    },
    setTouchPrefs({ mode = "", opacity = 0, scale = 0, layoutText = "" } = {}) {
      withStr(mode, (mp, ml) =>
        withStr(layoutText, (lp, ll) =>
          ex.ui_set_touch_prefs(mp, ml, Number(opacity) || 0, Number(scale) || 0, lp, ll),
        ),
      );
    },
    setInfo(info) {
      return withStr(JSON.stringify(info || {}), (p, l) => ex.ui_set_info(p, l)) !== 0;
    },
    setSlots(slots) {
      if (typeof ex.ui_set_unix_secs === "function") {
        ex.ui_set_unix_secs(Math.floor(Date.now() / 1000));
      }
      withStr(JSON.stringify(slots || []), (p, l) => ex.ui_set_slots(p, l));
    },
    setSlotThumb(slot, pngBytes) {
      const bytes = pngBytes instanceof Uint8Array ? pngBytes : null;
      withBytes(bytes, (p, l) => ex.ui_set_slot_thumb(slot >>> 0, p, l));
    },
    setControlsView(rows) {
      withStr(JSON.stringify(rows || []), (p, l) => ex.ui_set_controls_view(p, l));
    },
    setToast(msg) {
      withStr(msg || "", (p, l) => ex.ui_set_toast(p, l));
    },
    noteGamepad() {
      return ex.ui_note_gamepad() !== 0;
    },
    touchEvent(phase, id, x, y, w, h, coreAspect, squareAspect) {
      return ex.ui_touch_event(
        phase >>> 0,
        id | 0,
        Number(x) || 0,
        Number(y) || 0,
        w >>> 0,
        h >>> 0,
        Number(coreAspect) || 4 / 3,
        Number(squareAspect) || Number(coreAspect) || 4 / 3,
      ) >>> 0;
    },
    touchClear() {
      ex.ui_touch_clear();
    },
    getTouchInput(gameW, gameH) {
      const len = ex.ui_touch_input_json(gameW >>> 0, gameH >>> 0);
      return readOutJson(len) || { buttons: 0, axes: [0, 0, 0, 0], triggers: [0, 0], pointer: null };
    },
    placeGame(w, h, gameW, gameH, coreAspect, squareAspect, menuOpen = false) {
      const len = ex.ui_place_game(
        w >>> 0,
        h >>> 0,
        gameW >>> 0,
        gameH >>> 0,
        Number(coreAspect) || 4 / 3,
        Number(squareAspect) || Number(coreAspect) || 4 / 3,
        menuOpen ? 1 : 0,
      );
      return readOutJson(len);
    },
    updateTouchOverlay(canvas, w, h, coreAspect, squareAspect, menuOpen = false, force = false) {
      const len = ex.ui_touch_overlay_update(
        w >>> 0,
        h >>> 0,
        Number(coreAspect) || 4 / 3,
        Number(squareAspect) || Number(coreAspect) || 4 / 3,
        menuOpen ? 1 : 0,
        force ? 1 : 0,
      );
      if (!len) return null;
      const info = readOutJson(len);
      if (!info) return null;
      if (!info.visible) {
        canvas.hidden = true;
        return info;
      }
      if (canvas.width !== info.w || canvas.height !== info.h) {
        canvas.width = info.w;
        canvas.height = info.h;
      }
      const ctx = canvas.getContext("2d");
      if (!ctx) return info;
      const raw = mem();
      if (info.full) {
        const pixels = new Uint8ClampedArray(raw.buffer, info.ptr, info.len);
        ctx.putImageData(new ImageData(pixels, info.w, info.h), 0, 0);
      } else if (Array.isArray(info.regions)) {
        for (const r of info.regions) {
          const pixels = new Uint8ClampedArray(raw.buffer, r.ptr, r.len);
          ctx.putImageData(new ImageData(pixels, r.w, r.h), r.x, r.y);
        }
      }
      canvas.hidden = false;
      return info;
    },
    setMenuOpen(open) {
      if (open && typeof ex.ui_set_unix_secs === "function") {
        ex.ui_set_unix_secs(Math.floor(Date.now() / 1000));
      }
      ex.ui_menu_open(open ? 1 : 0);
    },
    isCapturingInput() {
      return ex.ui_menu_capturing() !== 0;
    },
    menuPress(code) {
      return ex.ui_menu_press(code >>> 0) !== 0;
    },
    menuKeyCapture(name) {
      return withStr(name, (p, l) => ex.ui_menu_key_capture(p, l)) !== 0;
    },
    menuPadCapture(name) {
      return withStr(name, (p, l) => ex.ui_menu_pad_capture(p, l)) !== 0;
    },
    menuPoint(x, y, kind = 0) {
      return ex.ui_menu_point(Number(x), Number(y), kind >>> 0) !== 0;
    },
    menuHover(active, x = 0, y = 0) {
      return ex.ui_menu_hover(active ? 1 : 0, Number(x), Number(y)) !== 0;
    },
    menuTouchDown(nowMs) {
      if (typeof ex.ui_set_now_ms === "function") {
        ex.ui_set_now_ms(Number.isFinite(nowMs) ? nowMs : (typeof performance !== "undefined" ? performance.now() : Date.now()));
      }
      ex.ui_menu_touch_down?.();
    },
    menuWheel(by) {
      if (typeof ex.ui_menu_wheel === "function") {
        ex.ui_menu_wheel(Number(by));
      } else {
        ex.ui_menu_scroll(Number(by));
      }
    },
    menuScroll(by, nowMs) {
      if (typeof ex.ui_set_now_ms === "function") {
        ex.ui_set_now_ms(Number.isFinite(nowMs) ? nowMs : (typeof performance !== "undefined" ? performance.now() : Date.now()));
      }
      return ex.ui_menu_scroll(Number(by)) !== 0;
    },
    menuScrollEnd(nowMs) {
      if (typeof ex.ui_set_now_ms === "function") {
        ex.ui_set_now_ms(Number.isFinite(nowMs) ? nowMs : (typeof performance !== "undefined" ? performance.now() : Date.now()));
      }
      ex.ui_menu_scroll_end?.();
    },
    menuTick(nowMs) {
      if (typeof ex.ui_menu_tick !== "function") return false;
      const ms = Number.isFinite(nowMs) ? nowMs : (typeof performance !== "undefined" ? performance.now() : Date.now());
      return ex.ui_menu_tick(ms) !== 0;
    },
    menuDrag(phase, x, y) {
      return ex.ui_menu_drag(phase >>> 0, Number(x), Number(y)) !== 0;
    },
    menuInputSource(gamepad) {
      ex.ui_menu_input_source(gamepad ? 1 : 0);
    },
    menuChanged() {
      return ex.ui_menu_changed() !== 0;
    },
    renderMenu(canvas, w, h, force = false) {
      if (!force && !ex.ui_menu_changed()) return false;
      const rw = Math.max(1, w | 0);
      const rh = Math.max(1, h | 0);
      const ptr = ex.ui_menu_render(rw, rh);
      if (!ptr) return false;
      if (canvas.width !== rw || canvas.height !== rh) {
        canvas.width = rw;
        canvas.height = rh;
      }
      const ctx = canvas.getContext("2d");
      if (!ctx) return false;
      const pixels = new Uint8ClampedArray(mem().buffer, ptr, rw * rh * 4);
      ctx.putImageData(new ImageData(pixels, rw, rh), 0, 0);
      return true;
    },
    takeActions() {
      const len = ex.ui_take_actions();
      return readOutJson(len) || [];
    },
  };
}
