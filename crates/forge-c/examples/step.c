/*
 * A program that steps a core itself, in C: it opens the test core with a game, holds right for
 * two seconds, reads back what each picture says, goes back to a state, and controls the game with
 * a call. tools/c-example.sh builds and runs it against the test core's library.
 *
 *     cc -std=c99 step.c -I../include -L DIR -lforge_testcore -o step && ./step FOLDER
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "emuforge.h"

/* The frame's number, from the colour of the test core's top left corner. */
static unsigned frame_of(const uint8_t *rgba, uint32_t width) {
    const uint8_t *dot = rgba + (8 * width + 8) * 4;
    return dot[0] | dot[1] << 8 | dot[2] << 16;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: step FOLDER\n");
        return 2;
    }
    if (emuforge_interface() >> 16 != EMUFORGE_INTERFACE >> 16) {
        fprintf(stderr, "another major version of the interface\n");
        return 1;
    }
    char game[4096], data[4096];
    snprintf(game, sizeof game, "%s/game.test", argv[1]);
    snprintf(data, sizeof data, "%s/data", argv[1]);
    FILE *file = fopen(game, "wb");
    if (!file) {
        return 1;
    }
    fputs("any bytes are a game", file);
    fclose(file);

    emuforge_options options = {
        .size = sizeof options,
        .game = game,
        .data_dir = data,
        .settings = "{\"speed\": 2}",
    };
    char *error = NULL;
    emuforge_session *session = emuforge_open(&options, &error);
    if (!session) {
        fprintf(stderr, "not opened: %s\n", error);
        emuforge_free(error);
        return 1;
    }
    emuforge_input input = {sizeof input, 1u << 3, {0}, {0}};
    uint32_t width = 0, height = 0;
    for (unsigned frame = 1; frame <= 120; frame++) {
        if (emuforge_step(session, &input, 1) != 0) {
            fprintf(stderr, "the game stopped\n");
            return 1;
        }
        const uint8_t *picture = emuforge_picture(session, &width, &height);
        if (frame_of(picture, width) != frame) {
            fprintf(stderr, "frame %u shows %u\n", frame, frame_of(picture, width));
            return 1;
        }
    }
    size_t frames = 0;
    double rate = 0;
    emuforge_sound(session, &frames, &rate);
    printf("%ux%u at %.2f frames a second, %zu sound frames at %.0f Hz\n", width, height,
           emuforge_frame_rate(session), frames, rate);

    size_t size = 0;
    uint8_t *state = emuforge_save(session, &size);
    emuforge_step(session, &input, 1);
    if (!state || emuforge_load(session, state, size) != 0) {
        fprintf(stderr, "the state was not loaded\n");
        return 1;
    }
    emuforge_free_bytes(state, size);
    if (frame_of(emuforge_picture(session, &width, &height), width) != 120) {
        fprintf(stderr, "the state did not give its picture back\n");
        return 1;
    }

    char *answer = emuforge_call(session, "{\"call\": \"save_state\", \"slot\": 1}");
    printf("%s\n", answer);
    int saved = strstr(answer, "\"ok\"") != NULL;
    emuforge_free(answer);
    for (char *event; (event = emuforge_next_event(session)); emuforge_free(event)) {
        printf("%s\n", event);
    }
    emuforge_close(session);
    if (!saved) {
        return 1;
    }
    printf("ok: 120 frames, a state, and a call\n");
    return 0;
}
