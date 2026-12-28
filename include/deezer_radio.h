/* SPDX-License-Identifier: GPL-3.0-or-later */
#ifndef DEEZER_RADIO_H
#define DEEZER_RADIO_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
#define SR_ABI 2u
/* The title adapter supplies snapshots; no game addresses cross this API.
 * Single game-thread producer for publish/command, one metadata reader.
 * destroy must run after both stop; it joins workers before returning.
 * All timestamps use CLOCK_MONOTONIC nanoseconds. */
enum sr_flags {
    SR_VALID=1, SR_SELECTED=2, SR_POWERED=4, SR_PAUSED=8,
    SR_INTERIOR=16,
    SR_DIALOGUE=128, SR_CINEMATIC=256, SR_FOCUSED=512, SR_WHEEL=1024, SR_RECEIVER_OFF=2048,
};
enum sr_command { SR_NEXT=1, SR_PREVIOUS=2, SR_FAVOURITE=3 };
typedef struct sr_vec3 { float x,y,z; } sr_vec3;
typedef struct sr_state {
    uint32_t size, abi, flags, reserved;
    uint64_t timestamp_ns;
    sr_vec3 source, listener, camera, camera_right;
    float receiver_volume; /* Linear gain matching Radio Volume, up to +2.5 dB */
    float radio_volume; /* 0..1, title's combined radio and master volume */
} sr_state;
typedef struct sr_info {
    uint32_t size, abi;
    char title[512], artist[512], status[256];
    uint64_t captured_frames, rendered_frames, underruns, overruns;
    uint32_t routed_streams, playing;
    uint64_t artwork_revision;
    uint64_t track_serial;
} sr_info;
/* Host-owned 48 kHz stereo f32 output. Callbacks must be thread-safe and remain
 * valid until destroy returns. write returns the number of accepted samples. */
typedef struct sr_output {
    void *context;
    size_t (*write)(void *, const float *, size_t);
    void (*flush)(void *);
    void (*favourite)(const char *owner, const char *id, uint64_t serial, uint32_t toggle);
} sr_output;
typedef struct sr_runtime sr_runtime;
uint64_t deezer_radio_now(void);
int32_t deezer_radio_startup_pause(void);
/* Returns NULL and writes an error on failure. No callbacks into the host. */
sr_runtime *deezer_radio_create(const char *data_dir, const sr_output *output, char *error, uint32_t error_size);
int32_t deezer_radio_publish(sr_runtime *, const sr_state *);
int32_t deezer_radio_command(sr_runtime *, uint32_t command, uint64_t serial);
int32_t deezer_radio_info(sr_runtime *, sr_info *);
/* 256 x 256 straight RGBA8 for the requested revision, or zero when unavailable. */
size_t deezer_radio_artwork(sr_runtime *, uint64_t revision, unsigned char *, size_t capacity);
/* PengVIn keeps the game off the network, so cover art is downloaded through the host: fetch
 * gets an https URL the backend allows and writes at most `capacity` bytes to `out`. It returns
 * the number of bytes, 0 on failure, or SIZE_MAX when the host cannot download at all, in which
 * case the backend tries itself. It polls `cancelled(context)` while it waits and gives up as soon
 * as that returns nonzero (shutdown, or another track). Set once, before create; NULL removes it. */
typedef size_t (*deezer_fetch_fn)(const char *url, unsigned char *out, size_t capacity,
                               int (*cancelled)(void *context), void *context);
void deezer_radio_set_fetch(deezer_fetch_fn fetch);
void deezer_radio_destroy(sr_runtime *);
#ifdef __cplusplus
}
#endif
#endif
