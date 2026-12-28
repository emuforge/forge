# Integrating emuforge Cores (`forge-c` v0.2)

Every emuforge emulator publishes a native shared library (`.so` on Linux/Android, `.dylib` on
macOS, `.dll` on Windows) exporting the `emuforge_*` C ABI declared in
[`include/emuforge.h`](include/emuforge.h).

This interface is designed specifically for front ends that want **first-class performance and rich
UX without libretro's constraints**:

- **Zero overhead on the hot path:**
  - `emuforge_present()` lets CPU cores write pixels once directly into host-mapped GPU memory
    (for example an OpenGL PBO or Metal/Vulkan staging buffer), and lets Vulkan cores (`xbemu`,
    `n64emu`) share external memory FDs and binary semaphores with zero GPU readback.
  - `emuforge_sound()` returns a direct lent `const int16_t *` pointer with zero copies for
    stepped cores; `emuforge_set_sound_host()` lets live (`Pace::Own`) cores push audio directly
    from their own audio threads into the host ring buffer.
  - No JSON parsing or heap allocation happens during the frame loop (`emuforge_step`,
    `emuforge_present`, `emuforge_sound`, `emuforge_motors`, `emuforge_set_pointer`,
    `emuforge_set_keys`, `emuforge_set_setting`).
- **Unified stepped and live cores:** The same ABI runs deterministic stepped consoles (NES, SNES,
  GBA, DS, Mega Drive, ...) and live multi-threaded consoles (Xbox) via `emuforge_pace()`,
  `emuforge_set_running()`, a thread-safe `waker` callback, and `emuforge_set_sound_host()`.
- **Built-in integrator convenience hooks (no game required):**
  - `emuforge_hello()` returns rich machine-readable JSON describing the emulator, canonical
    `system_id`, file extensions, `own_screen`, buttons, axes, settings schema, license, and
    repository.
  - `emuforge_controller_svg()` and `emuforge_controller_layout()` return the console's brand-free
    controller vector diagram and normalized button/stick coordinate layout (`guides/controllers.md`).
  - `emuforge_icon_png()` returns the emulator's PNG icon.
  - `emuforge_identify(path)` computes the canonical emuforge game ID (matching the compatibility
    database and lab) and parses internal cartridge/disc headers without linking any emulator code.
  - `emuforge_identify_through(path, files)` (since 0.7) does the same for a game that the host
    reads, such as a disc's image that only the host's app can open.
- **Panic safety & ABI stability:** No Rust panic ever unwinds across C. Every input/options/host
  struct starts with `uint32_t size = sizeof(...)` so new fields remain forward-compatible.

---

## 1. Discovering & Downloading Cores via the Hub Manifest

emuforge publishes a single rate-limit-free JSON manifest from the hub at:

```text
https://emuforge.org/hub/api/v1/manifest.json
```

Each emulator entry lists:
- `id`, `system_id`, `system_name`, `about`, `source` (`emuforge/<id>`), and `license`
- `channels.stable` and `channels.nightly`, each with `tag`, `date`, and per-platform `assets`
  (including direct download URLs, `kind` such as `core` / `libretro` / `standalone` / `wasm`,
  `capabilities: ["emuforge-c", "libretro"]`, `platform`, `library` filename, and `sha256`).

Stepped emulators ship a single dual-export shared library exporting both `emuforge_*` and
`retro_*` symbols (zero runtime overhead, zero duplicate builds). Live/GPU-only cores (such as
`xbemu`) ship a pure `emuforge_*` library (`libxbemu_core.so` / `xbemu_core.dll` /
`libxbemu_core.dylib`). Always prefer `emuforge_*` symbols when both exist.

---

## 2. Probing a Core Library (Before Opening Any Game)

1. Load the shared library (`dlopen` / `LoadLibrary` / Rust `libloading` / `forge_c::host::Found`).
2. Call `emuforge_interface()` and check the major version in the upper 16 bits:
   ```c
   if ((emuforge_interface() >> 16) != (EMUFORGE_INTERFACE >> 16)) {
       /* incompatible major ABI */
   }
   ```
3. Call `emuforge_hello()` to read lent UTF-8 JSON describing the core:
   ```json
   {
     "interface": "0.1",
     "abi": 2,
     "emulator": {
       "name": "nesemu",
       "version": "0.0.1",
       "commit": "abc1234",
       "system_id": "nes",
       "system_name": "Nintendo Entertainment System",
       "files": ["nes", "fds", "qd", "zip"],
       "own_screen": false,
       "opens": "files",
       "license": "MPL-2.0",
       "repository": "emuforge/nesemu"
     },
     "buttons_schema": [{"name": "a", "pad": "east"}, ...],
     "settings_schema": [{"id": "region", "name": "Region", "kind": "choice", ...}],
     "assets": {
       "controller_svg": true,
       "controller_layout": true,
       "icon_png": true,
       "identify": true
     }
   }
   ```
4. Optionally fetch UI assets directly from the core:
   - `const char *svg = emuforge_controller_svg();` (viewBox `0 0 400 260`, rasterize with `resvg`
     or your UI's SVG engine)
   - `const char *layout = emuforge_controller_layout();` (TOML with normalized `[[control]]` and
     `[[stick]]` coordinates matching `buttons_schema` and runtime `axes`)
   - `const uint8_t *png = emuforge_icon_png(&size);`
5. Identify ROMs/discs in the user's library without launching a game:
   ```c
   char *id_json = emuforge_identify("/path/to/game.nes");
   /* {"ok": {"id": "<40-hex-sha1>", "label": "...", "serial": "...", "header_skip": 16}} */
   emuforge_free(id_json);
   ```

---

## 3. Opening a Session & Running Zero-Overhead Frames

### Opening a Game

```c
emuforge_options opts = {
    .size = sizeof opts,
    .game = "/path/to/game.nes",
    .data_dir = "/path/to/data/nesemu",
    .settings = "{\"region\": \"Auto\"}",
    .waker = my_thread_safe_waker, /* required for live cores (EMUFORGE_PACE_OWN) */
    .waker_ctx = my_ctx,
    .flags = 0,                    /* 0 = host owns settings; EMUFORGE_OPEN_FILES = core files */
};
char *err = NULL;
emuforge_session *session = emuforge_open(&opts, &err);
```

Query runtime capabilities once after opening via `emuforge_session_info(session)` (free with
`emuforge_free`): `title`, `id`, `pace`, `rumbles`, `uses_mouse`, `axes`, `analog`, `keys`,
`memory`, `sound_rate`, `frame_rate`, `square`, `preferred_shape`.

### Stepped Core Loop (`emuforge_pace(session) == EMUFORGE_PACE_STEPS`)

```c
/* 1. Optional mouse/touch/lightgun and extra console keys */
if (uses_mouse) {
    emuforge_set_pointer(session, x, y, left_down, right_down, on_screen);
}
if (has_extra_keys) {
    emuforge_set_keys(session, keys_lo, keys_hi);
}

/* 2. Run one frame (zero heap allocations) */
emuforge_step(session, inputs, player_count);

/* 3. Zero-copy presentation into your mapped GPU upload buffer (or Vulkan SharedBuffer) */
emuforge_screen_host screen = {
    .size = sizeof screen,
    .ctx = my_gpu_ctx,
    .map_pixels = my_map_pbo_rgba8,
    .viewport = my_viewport_query,       /* optional, for vector cores like vexemu */
    .sharing = my_vk_sharing_query,      /* optional, Unix Vulkan/GL interop */
    .share_buffers = my_vk_import_fds,   /* optional, Unix Vulkan/GL interop */
    .show_shared = my_vk_present_shared, /* optional, Unix Vulkan/GL interop */
};
int presented = emuforge_present(session, &screen);
/* presented == 1: new frame written; 0: unchanged (skip upload); -1: core error */

/* 4. Zero-copy lent stereo i16 audio */
size_t frames = 0;
double rate = 0.0;
const int16_t *pcm = emuforge_sound(session, &frames, &rate);
/* Feed `frames * 2` samples to your audio resampler/ring immediately */

/* 5. Optional dual-motor rumble */
if (rumbles) {
    float low = 0.0f, high = 0.0f;
    emuforge_motors(session, player, &low, &high);
}
```

### Live Core Loop (`emuforge_pace(session) == EMUFORGE_PACE_OWN`, e.g. `xbemu`)

1. Immediately after `emuforge_open()`, call `emuforge_set_sound_host(session, &sound_host)` so the
   core's audio threads push directly into your ring buffer and pace against your audio device.
2. Call `emuforge_step()` to deliver current controller state (it returns immediately without
   blocking).
3. Whenever the core invokes your `waker` callback (from its rendering thread), wake your main loop
   and call `emuforge_present(session, &screen)`. If `presented == 0`, skip presenting.
4. When your pause menu opens, call `emuforge_set_running(session, 0)` (and `1` on resume).

---

## 4. Settings, Savestates, Battery Saves & Control Calls

- **Settings are a flat list of data:** Per emuforge's commandments, cores expose one flat list of
  settings (`settings_schema` in `emuforge_hello()`). Front ends own grouping, categorization,
  help text, and per-game override layering.
  - Fast live updates: `emuforge_set_setting(session, index, value)` (no JSON).
  - Conditional visibility per game: `emuforge_shows_setting(session, index)`.
- **Savestates:**
  - Simple in-memory states (rewind, run-ahead, netplay): `emuforge_save()` / `emuforge_load()`.
  - Sidecar-aware slot states (Xbox HDD deltas): `emuforge_save_into()` / `emuforge_load_from()`.
- **Battery / SRM Save Import & Export:**
  - Read current save RAM (zero copy): `emuforge_save_data(session, &size)`.
  - Import external `.srm`/`.sav` bytes live: `emuforge_load_save_data(session, bytes, size)`.
  - Per-port memory card / Controller Pak data: `emuforge_card_data(session, port, &size)`.
- **Control channel (`emuforge_call`):** All 18 JSON control calls from `guides/frontends.md`
  (`info`, `settings`, `set`, `slots`, `save_state`, `load_state`, `reset`, `screenshot`, `memory`,
  `read_memory`, `write_memory`, `quit`, ...) work identically across C, `--core`, and `--control`.

---

## 5. Rust Front Ends (`forge-c::host`)

Rust front ends can skip writing FFI glue entirely by using `forge_c::host::Found`:

```rust
use forge_c::host::Found;

let cores = Found::find(Path::new("/path/to/cores"));
for found in &cores {
    println!("{} {} (system={:?})", found.name, found.version, found.system_id);
    if let Some(svg) = &found.controller_svg { /* render with resvg */ }
    let core: forge_app::standalone::Core = found.core()?;
    // Run `core` directly inside `forge_app::shell` with zero extra frame copies!
}
```

See `emuforge/frontend` for the full reference implementation of dynamic core discovery, Chromium-style
auto-updating from `manifest.json`, categorized settings menus, interactive controller SVG setup,
save management, and in-app compatibility reporting.
