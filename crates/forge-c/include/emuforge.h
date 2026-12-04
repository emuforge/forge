/*
 * emuforge.h: emuforge's core interface in C, version 0.1.
 *
 * Every emuforge core can be loaded as a library with these functions. The specification is
 * "Cores and front ends" in emuforge's harness (guides/frontends.md), and the calls that are
 * not functions here are its control messages, as JSON, through emuforge_call().
 *
 * - A session is one game. It is used by one thread at a time: the one that opened it.
 * - Memory is freed by the side that made it: what a function here gives is freed with
 *   emuforge_free() or emuforge_free_bytes(), and what is lent is valid until the next call
 *   with the same session.
 * - Every structure starts with its size, so that it can grow. Set it to sizeof the structure.
 * - No function ends the program, and no panic of the core crosses into C: an error is an
 *   answer.
 * - While the version is 0.x, it can change at any time.
 *
 * This header is MPL-2.0 (forge). The core that a library has decides the license of a
 * program that loads it or links it: most are GPL-3.0-or-later, and some GPL-3.0-only or
 * MPL-2.0. Whoever gives out such a program has to follow that license.
 */
#ifndef EMUFORGE_H
#define EMUFORGE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The version of this interface: the major version in the upper 16 bits. */
#define EMUFORGE_INTERFACE ((0u << 16) | 1u)

/* How many players a session has input for. */
#define EMUFORGE_PLAYERS 4

typedef struct emuforge_session emuforge_session;

/* What a session is opened with. */
typedef struct emuforge_options {
    uint32_t size;        /* sizeof(emuforge_options) */
    const char *game;     /* the game's file, UTF-8 */
    const char *data_dir; /* where its saves and savestates are kept, UTF-8 */
    const char *settings; /* settings before the game starts, as a JSON object of ids and
                             values ({"region": "Europe"}), or NULL */
} emuforge_options;

/* What one player holds in a frame. */
typedef struct emuforge_input {
    uint32_t size;        /* sizeof(emuforge_input) */
    uint32_t buttons;     /* a bit for each of the controller's buttons, in the order of
                             "buttons" in emuforge_hello() */
    int16_t axes[4];      /* sticks, from -32767 to 32767, up and right above zero */
    uint8_t pressure[16]; /* how far the buttons that say so are pressed, 0 to 255 */
} emuforge_input;

/* The version of the interface that the library has: compare it with EMUFORGE_INTERFACE. */
uint32_t emuforge_interface(void);

/* What the core is, as JSON: its name, version, files, buttons, settings with their defaults,
 * and the calls and events that it has. It needs no game. Lent until the library is unloaded. */
const char *emuforge_hello(void);

/* Opens a game. NULL when it cannot be opened: then *error (when error is not NULL) is why, as
 * JSON ({"code": "failed", "text": "..."}), to free with emuforge_free(). */
emuforge_session *emuforge_open(const emuforge_options *options, char **error);

/* Ends the game: its saves are kept. */
void emuforge_close(emuforge_session *session);

/* Runs one frame, with what each of `players` players holds (up to EMUFORGE_PLAYERS; the
 * others hold nothing). 0 when it ran, -1 when the game stopped with an error, which "info"
 * says, and nothing runs until a state is loaded or it is reset. */
int emuforge_step(emuforge_session *session, const emuforge_input *input, size_t players);

/* The last frame's picture: four bytes for each dot (red, green, blue, 255), the top row first,
 * with no gaps. Lent. */
const uint8_t *emuforge_picture(emuforge_session *session, uint32_t *width, uint32_t *height);

/* The last frame's sound: `*frames` pairs of 16-bit samples, left and right, at `*rate` pairs
 * a second. Lent. */
const int16_t *emuforge_sound(emuforge_session *session, size_t *frames, double *rate);

/* How many frames a second the game has now. */
double emuforge_frame_rate(emuforge_session *session);

/* The whole state as bytes, for rewind, run-ahead, a search or a test; NULL when it cannot be
 * saved now. Free it with emuforge_free_bytes(). */
uint8_t *emuforge_save(emuforge_session *session, size_t *size);

/* Goes on from a state that emuforge_save() gave: 0, or -1 when it cannot be used, and then
 * nothing changed. */
int emuforge_load(emuforge_session *session, const uint8_t *state, size_t size);

/* Which players are plugged in: bit n for player n + 1. The first one always is. */
void emuforge_plug(emuforge_session *session, uint32_t players);

/* Any control message, as one JSON object ({"call": "save_state", "slot": 3}), and its
 * answer as JSON ({"ok": ...} or {"error": {"code": ..., "text": ...}}). Free it with
 * emuforge_free(). */
char *emuforge_call(emuforge_session *session, const char *call);

/* The next event, as JSON ({"event": "state_saved", "slot": 3}), or NULL when there is none.
 * Free it with emuforge_free(). */
char *emuforge_next_event(emuforge_session *session);

/* Frees text that a function here gave. */
void emuforge_free(char *text);

/* Frees bytes that emuforge_save() gave. */
void emuforge_free_bytes(uint8_t *bytes, size_t size);

#ifdef __cplusplus
}
#endif

#endif
