/*
 * emuforge.h: emuforge's zero-overhead core interface in C, version 0.2.
 *
 * Every emuforge core can be loaded as a dynamic library with these functions. The specification is
 * "Cores and front ends" in emuforge's harness (guides/frontends.md), and the integrator guide is
 * crates/forge-c/INTEGRATION.md.
 *
 * Design principles:
 * - Zero overhead on the hot path:
 *   - emuforge_present() lets a core write directly into host-mapped GPU memory (zero copy) or
 *     export Vulkan external memory buffers + semaphores (zero GPU readback).
 *   - emuforge_sound() returns a direct lent pointer (zero copy) for stepped cores, and
 *     emuforge_set_sound_host() pushes directly from live core audio threads into the host ring.
 *   - Frame-loop calls (step, present, sound, motors, pointer, keys, set_setting) never touch JSON.
 * - Full support for both stepped cores (NES, SNES, GBA, DS, ...) and live cores (Xbox).
 * - Rich integrator convenience hooks (no game required):
 *   - emuforge_hello(): canonical system id, extensions, buttons, axes, settings, capabilities.
 *   - emuforge_controller_svg() / emuforge_controller_layout(): brand-free controller diagram &
 *     normalized button/stick coordinates (guides/controllers.md).
 *   - emuforge_icon_png(): emulator icon PNG.
 *   - emuforge_identify(): canonical emuforge game id and header metadata.
 * - Panic-safe: no panic crosses into C; errors are returned cleanly.
 * - Forward-compatible structs: every struct starts with `uint32_t size = sizeof(...)`.
 *
 * This header is MPL-2.0 (forge). The core library loaded at runtime decides the license of a
 * distribution that bundles it.
 */
#ifndef EMUFORGE_H
#define EMUFORGE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The version of this interface: major version in the upper 16 bits, minor in the lower 16. */
#define EMUFORGE_INTERFACE ((0u << 16) | 7u)

/* How many players a session has input for. */
#define EMUFORGE_PLAYERS 4

/* Session pace kinds returned by emuforge_pace(). */
#define EMUFORGE_PACE_STEPS 0u
#define EMUFORGE_PACE_OWN   1u

/* Option flags for emuforge_options.flags. */
#define EMUFORGE_OPEN_FILES 1u /* Core reads/writes settings.txt & controls.txt in data_dir */

typedef struct emuforge_session emuforge_session;

/* Waker callback for live (EMUFORGE_PACE_OWN) cores when a new frame is ready. Thread-safe. */
typedef void (*emuforge_waker_fn)(void *ctx);

/* Files that the host has, such as a server's, for a core that reads its game by its places. The
 * core calls these from any of its threads, until emuforge_close() returns. Since 0.3. */
typedef struct emuforge_files {
    uint32_t size; /* sizeof(emuforge_files) */
    void *ctx;
    /* Opens a file by its path, which is in the folder of the game or of a disc that is put in,
     * and writes its length. Returns a number for it, or -1 when there is none. */
    int64_t (*open)(void *ctx, const char *path, uint64_t *length);
    /* Reads exactly `count` bytes from `offset` on, and waits until they are there. Returns 0, or
     * -1 when they cannot be read. */
    int (*read)(void *ctx, int64_t file, uint64_t offset, uint8_t *bytes, size_t count);
    void (*close)(void *ctx, int64_t file);
} emuforge_files;

/* What a session is opened with. Zero-initialize unknown trailing fields. */
typedef struct emuforge_options {
    uint32_t size;             /* sizeof(emuforge_options) */
    const char *game;          /* the game's file, UTF-8 */
    const char *data_dir;      /* where its saves and savestates are kept, UTF-8 */
    const char *settings;      /* settings before start, as JSON object ({"region": "Europe"}), or NULL */
    emuforge_waker_fn waker;   /* optional waker callback for live cores, or NULL */
    void *waker_ctx;           /* user pointer passed to waker */
    uint32_t flags;            /* bitmask of EMUFORGE_OPEN_* flags */
    const emuforge_files *files; /* reads the game and the files beside it, or NULL: by their paths */
} emuforge_options;

/* What one player holds in a frame. */
typedef struct emuforge_input {
    uint32_t size;        /* sizeof(emuforge_input) */
    uint32_t buttons;     /* a bit for each of the controller's buttons, in hello() order */
    int16_t axes[4];      /* sticks, from -32767 to 32767, up and right above zero */
    uint8_t pressure[16]; /* how far analog buttons are pressed, 0 to 255 */
} emuforge_input;

/* One shared Vulkan/GPU external memory buffer (Unix FD-based). */
typedef struct emuforge_shared_buffer {
    uint32_t id;
    int32_t memory_fd;    /* opaque memory FD; ownership transfers to host on share_buffers()==0 */
    uint64_t allocation;
    uint64_t size;
    uint8_t dedicated;
    int32_t ready_fd;     /* binary semaphore FD signaled by core when frame ready */
    int32_t released_fd;  /* binary semaphore FD signaled by host when buffer released */
} emuforge_shared_buffer;

/* One picture located inside a previously shared GPU buffer. */
typedef struct emuforge_shared_picture {
    uint32_t id;
    uint32_t width;
    uint32_t height;
    uint64_t offset;
    uint32_t stride;
} emuforge_shared_picture;

/* One picture exported as a Linux DRM PRIME DMA-BUF (Unix, since 0.4). */
typedef struct emuforge_dmabuf_picture {
    uint32_t size;        /* sizeof(emuforge_dmabuf_picture) */
    int32_t fd;           /* borrowed DMA-BUF FD, valid for the duration of show_dmabuf() */
    uint32_t width;
    uint32_t height;
    uint64_t offset;
    uint32_t stride;
    uint32_t drm_format;  /* DRM FourCC (0x34324241 = ABGR8888 for RGBA8 in memory) */
    uint64_t modifier;    /* DRM format modifier (0 = DRM_FORMAT_MOD_LINEAR) */
} emuforge_dmabuf_picture;

/* One picture exported as a macOS IOSurfaceRef (macOS, since 0.6). */
typedef struct emuforge_iosurface_picture {
    uint32_t size;          /* sizeof(emuforge_iosurface_picture) */
    void *iosurface;        /* borrowed IOSurfaceRef, valid until show_iosurface/wait_iosurface */
    uint32_t iosurface_id;  /* optional IOSurfaceGetID(), or 0 */
    uint32_t width;
    uint32_t height;
    uint32_t bytes_per_row; /* row stride in bytes */
    uint32_t pixel_format;  /* FourCC (0x52474241 = 'RGBA' / kCVPixelFormatType_32RGBA) */
} emuforge_iosurface_picture;

/* One picture in an Android AHardwareBuffer (Android, since 0.7). */
typedef struct emuforge_hardware_picture {
    uint32_t size;          /* sizeof(emuforge_hardware_picture) */
    void *buffer;           /* borrowed AHardwareBuffer*; the host acquires its own reference */
    uint32_t width;         /* the shown part */
    uint32_t height;
    uint32_t left;          /* where the shown part starts in the buffer */
    uint32_t top;
    int rgba;               /* non-zero: RGBA8. 0: BT.709 YUV */
    int full_range;         /* whether YUV luma takes the whole byte */
    int32_t ready_fd;       /* sync file to wait for before reading, or -1; the host owns it */
    void *give_back_ctx;
    /* Called exactly once, on any thread, whether or not show_hardware() returned 0: when the host
     * does not show the picture any more, with a sync file after which it does not read the buffer
     * (or -1), which the core owns. It can come after emuforge_close(), so the host keeps the
     * core's library loaded until then. */
    void (*give_back)(void *give_back_ctx, int32_t released_fd);
} emuforge_hardware_picture;

/* Host presentation callbacks for zero-copy emuforge_present(). */
typedef struct emuforge_screen_host {
    uint32_t size; /* sizeof(emuforge_screen_host) */
    void *ctx;
    /* Returns a writable RGBA8 buffer of at least width*height*4 bytes (writes *out_len). */
    uint8_t *(*map_pixels)(void *ctx, uint32_t width, uint32_t height, size_t *out_len);
    /* Optional: returns 1 and writes viewport (w, h) for vector/resolution-independent renderers. */
    int (*viewport)(void *ctx, uint32_t *width, uint32_t *height);
    /* Optional (Unix GPU sharing): writes up to max_devices 16-byte device UUIDs + 16-byte driver UUID.
     * Returns number of device UUIDs written, or 0 if GPU sharing is unavailable. */
    size_t (*sharing)(void *ctx, uint8_t (*devices)[16], size_t max_devices, uint8_t driver[16]);
    /* Optional (Unix GPU sharing): imports `count` buffers. Returns 0 on success (taking FD ownership). */
    int (*share_buffers)(void *ctx, const emuforge_shared_buffer *buffers, size_t count);
    /* Optional (Unix GPU sharing): presents a shared picture. Returns 0 on success. */
    int (*show_shared)(void *ctx, const emuforge_shared_picture *picture);
    /* Optional (Unix DMA-BUF zero-copy, since 0.4): returns non-zero if show_dmabuf is supported. */
    int (*accepts_dmabuf)(void *ctx);
    /* Optional (Unix DMA-BUF zero-copy, since 0.4): consumes one DMA-BUF picture before returning.
     * Returns 0 on success. */
    int (*show_dmabuf)(void *ctx, const emuforge_dmabuf_picture *picture);
    /* Optional (Unix async DMA-BUF ring, since 0.5): returns non-zero if show_dmabuf_async and
     * wait_dmabuf are supported. */
    int (*accepts_dmabuf_ring)(void *ctx);
    /* Optional (Unix async DMA-BUF ring, since 0.5): submits ring slot `id` (non-zero) for
     * asynchronous encoding. The core must call wait_dmabuf(id) before overwriting or
     * wait_dmabuf(0) before closing/reallocating the backing fd. Returns 0 on success. */
    int (*show_dmabuf_async)(void *ctx, uint64_t id, const emuforge_dmabuf_picture *picture);
    /* Optional (Unix async DMA-BUF ring, since 0.5): blocks until slot `id` (or all in-flight
     * slots when `id == 0`) is no longer read by the host. */
    void (*wait_dmabuf)(void *ctx, uint64_t id);
    /* Optional (macOS IOSurface zero-copy, since 0.6): returns non-zero if show_iosurface is
     * supported. */
    int (*accepts_iosurface)(void *ctx);
    /* Optional (macOS IOSurface zero-copy, since 0.6): consumes one IOSurface picture before
     * returning. Returns 0 on success. */
    int (*show_iosurface)(void *ctx, const emuforge_iosurface_picture *picture);
    /* Optional (macOS async IOSurface ring, since 0.6): returns non-zero if show_iosurface_async
     * and wait_iosurface are supported. */
    int (*accepts_iosurface_ring)(void *ctx);
    /* Optional (macOS async IOSurface ring, since 0.6): submits ring slot `id` (non-zero) for
     * asynchronous presentation or encoding. Returns 0 on success. */
    int (*show_iosurface_async)(void *ctx, uint64_t id, const emuforge_iosurface_picture *picture);
    /* Optional (macOS async IOSurface ring, since 0.6): blocks until slot `id` (or all in-flight
     * slots when `id == 0`) is no longer read by the host. */
    void (*wait_iosurface)(void *ctx, uint64_t id);
    /* Optional (Android zero-copy, since 0.7): returns 1 if show_hardware shows pictures now, 2 if
     * it will once the app has its window (drop the picture and give the next one), or 0. */
    int (*accepts_hardware)(void *ctx);
    /* Optional (Android zero-copy, since 0.7): shows a picture until another is shown. Returns 0
     * on success. The host takes ready_fd and calls give_back whatever it returns. */
    int (*show_hardware)(void *ctx, const emuforge_hardware_picture *picture);
} emuforge_screen_host;

/* Host sound sink callbacks for zero-copy live (EMUFORGE_PACE_OWN) core audio. */
typedef struct emuforge_sound_host {
    uint32_t size; /* sizeof(emuforge_sound_host) */
    void *ctx;
    void (*push)(void *ctx, const int16_t *samples, size_t len);
    size_t (*queued)(void *ctx);
    size_t (*period)(void *ctx);
    size_t (*capacity)(void *ctx);
    /* Registers a drain notification callback invoked from the host audio thread. The host must
     * not call it once emuforge_close() is called, and waits for a call that is still running. */
    void (*on_drained)(void *ctx, void (*cb)(void *cb_ctx), void *cb_ctx);
} emuforge_sound_host;

/* --- Metadata & Integrator Convenience Hooks (no game needed) --- */

uint32_t emuforge_interface(void);
const char *emuforge_hello(void);
const char *emuforge_controller_svg(void);
const char *emuforge_controller_layout(void);
const uint8_t *emuforge_icon_png(size_t *size);
char *emuforge_identify(const char *path);
/* As emuforge_identify(), for a game that the host reads (since 0.7): `files` may be NULL, and is
 * not used after this returns. */
char *emuforge_identify_through(const char *path, const emuforge_files *files);

/* --- Session Lifecycle --- */

emuforge_session *emuforge_open(const emuforge_options *options, char **error);
void emuforge_close(emuforge_session *session);
uint32_t emuforge_pace(emuforge_session *session);
void emuforge_set_running(emuforge_session *session, int running);
char *emuforge_session_info(emuforge_session *session);

/* --- Zero-Overhead Frame Loop --- */

int emuforge_step(emuforge_session *session, const emuforge_input *input, size_t players);
void emuforge_set_pointer(
    emuforge_session *session, int32_t x, int32_t y, int left, int right, int on_screen
);
void emuforge_set_keys(emuforge_session *session, uint64_t lo, uint64_t hi);

/* Zero-copy presentation. Returns 1 if a new picture was presented, 0 if unchanged, -1 on error. */
int emuforge_present(emuforge_session *session, const emuforge_screen_host *host);

/* Simple CPU fallback returning RGBA8 bytes lent until the next call. */
const uint8_t *emuforge_picture(emuforge_session *session, uint32_t *width, uint32_t *height);

/* Zero-copy lent stereo i16 audio slice for stepped cores. */
const int16_t *emuforge_sound(emuforge_session *session, size_t *frames, double *rate);

/* Attaches a host audio ring for live (EMUFORGE_PACE_OWN) cores. */
void emuforge_set_sound_host(emuforge_session *session, const emuforge_sound_host *host);

double emuforge_frame_rate(emuforge_session *session);
double emuforge_square(emuforge_session *session);
double emuforge_preferred_shape(emuforge_session *session);

/* Which of its system's controllers the game reads now ("digital", "dualshock"), for the controls on a
 * touch screen. "-analog" after it: the game reads a stick's way. After a ';' come those controls that
 * only some games have, with what they are called: "drive;brake;gear_up;gear_down;x1=turbo". Writes at most `size` bytes of its name into `name`, without a zero at the end, and
 * returns its length, or 0 when the core does not say. It can change while the game runs. Optional,
 * since 0.3. */
size_t emuforge_controller(emuforge_session *session, char *name, size_t size);

/* --- Rumble, Plugs, Settings & Reset --- */

void emuforge_plug(emuforge_session *session, uint32_t players);
void emuforge_set_rumble_enabled(emuforge_session *session, int on);
void emuforge_motors(emuforge_session *session, uint32_t player, float *low, float *high);
void emuforge_set_setting(emuforge_session *session, uint32_t index, int32_t value);
int emuforge_shows_setting(emuforge_session *session, uint32_t index);
int emuforge_reset_button(emuforge_session *session);

/* --- State & Save Data --- */

uint8_t *emuforge_save(emuforge_session *session, size_t *size);
int emuforge_load(emuforge_session *session, const uint8_t *state, size_t size);
uint8_t *emuforge_save_into(
    emuforge_session *session, const char *files_dir, size_t *size, char **files_json
);
int emuforge_load_from(
    emuforge_session *session, const uint8_t *state, size_t size, const char *files_dir
);
const uint8_t *emuforge_save_data(emuforge_session *session, size_t *size);
int emuforge_load_save_data(emuforge_session *session, const uint8_t *data, size_t size);
const uint8_t *emuforge_card_data(emuforge_session *session, uint32_t port, size_t *size);

/* --- Control Messages & Memory Freeing --- */

char *emuforge_call(emuforge_session *session, const char *call);
char *emuforge_next_event(emuforge_session *session);
void emuforge_free(char *text);
void emuforge_free_bytes(uint8_t *bytes, size_t size);

#ifdef __cplusplus
}
#endif

#endif
