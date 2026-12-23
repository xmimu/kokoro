/*
 * Kokoro audio middleware - C ABI
 *
 * The host creates an engine, loads assets, registers events and drives
 * rendering explicitly with kokoro_engine_render_interleaved(). The rendered
 * PCM (interleaved f32) can be sent to any audio API or written to disk.
 *
 * All functions are panic-safe. Functions returning int return KOKORO_OK (0)
 * on success and a negative error code on failure. Functions returning a
 * handle/pointer return 0/NULL on failure.
 */

#ifndef KOKORO_H
#define KOKORO_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define KOKORO_OK 0
#define KOKORO_ERR_NULL (-1)
#define KOKORO_ERR_UTF8 (-2)
#define KOKORO_ERR_ENGINE (-3)
#define KOKORO_ERR_PANIC (-4)
#define KOKORO_ERR_INVALID (-5)

#define KOKORO_MASTER_BUS 0

typedef struct KokoroEngine KokoroEngine;

typedef struct KokoroEngineConfig {
    uint32_t sample_rate;     /* Output sample rate in Hz (e.g. 48000). */
    uint16_t channels;        /* 1 (mono) or 2 (stereo). */
    uint32_t max_block_size;  /* Maximum internal block size in frames. */
    uint32_t max_voices;      /* Maximum simultaneous voices. */
    uint32_t max_buses;       /* Maximum mixer buses including master. */
    uint32_t max_emitters;    /* Maximum spatial emitters. */
    uint32_t max_commands;    /* Command queue capacity. */
} KokoroEngineConfig;

typedef struct KokoroEventDesc {
    const char* name;          /* Null-terminated UTF-8 event name. */
    uint32_t bus_id;           /* Target bus (0 = master). */
    uint32_t clip_count;       /* Number of clips (> 0). */
    const uint64_t* asset_ids; /* Array of clip asset ids. */
    const float* clip_volumes; /* Optional per-clip volumes (null -> 1.0). */
    const float* clip_pitches; /* Optional per-clip pitches (null -> 1.0). */
    const float* clip_weights; /* Optional per-clip weights (null -> 1.0). */
    float volume;              /* Event volume. */
    float pitch;               /* Event pitch. */
    uint32_t selection_mode;   /* 0 = single, 1 = random, 2 = weighted random. */
    uint32_t loop_mode;        /* 0 = once, 1 = loop. */
    uint32_t priority;         /* Voice priority 0..255. */
    uint32_t max_instances;    /* Max concurrent instances; 0 = unlimited. */
    uint32_t concurrency_mode; /* 0 = reject, 1 = steal oldest. */
    uint32_t spatial_enabled;  /* Non-zero enables 3D spatialization. */
    float fade_in_ms;          /* Fade-in time in ms. */
    float fade_out_ms;         /* Default fade-out time in ms. */
    float volume_randomization;/* Volume randomization in [0, 1]. */
    float pitch_randomization; /* Pitch randomization in semitones. */
} KokoroEventDesc;

typedef struct KokoroStats {
    uint32_t active_voices;
    uint32_t peak_voices;
    uint64_t sample_position;
    uint64_t total_plays;
    uint64_t completed_voices;
    uint64_t stolen_voices;
    uint64_t rejected_plays;
    uint64_t dropped_commands;
    uint64_t commands_processed;
    double audio_time_seconds;
    float master_peak;
    uint32_t last_block_frames;
} KokoroStats;

KokoroEngineConfig kokoro_engine_config_default(void);

KokoroEngine* kokoro_engine_create(const KokoroEngineConfig* config);
void kokoro_engine_destroy(KokoroEngine* engine);

int kokoro_engine_load_asset_file(KokoroEngine* engine, const char* path,
                                  uint64_t* out_asset_id);
int kokoro_engine_load_asset_bytes(KokoroEngine* engine, const char* key,
                                   const uint8_t* data, size_t len,
                                   const char* extension,
                                   uint64_t* out_asset_id);

int kokoro_engine_create_bus(KokoroEngine* engine, const char* name,
                             uint32_t parent_bus, uint32_t* out_bus_id);
int kokoro_engine_set_bus_volume(KokoroEngine* engine, uint32_t bus_id,
                                 float volume);
int kokoro_engine_set_bus_mute(KokoroEngine* engine, uint32_t bus_id,
                               bool muted);
int kokoro_engine_set_bus_solo(KokoroEngine* engine, uint32_t bus_id,
                               bool solo);

int kokoro_engine_register_event(KokoroEngine* engine,
                                 const KokoroEventDesc* desc,
                                 uint64_t* out_event_id);
int kokoro_engine_unregister_event(KokoroEngine* engine, const char* name);

uint64_t kokoro_engine_play_event(KokoroEngine* engine, const char* name);
uint64_t kokoro_engine_play_event_at(KokoroEngine* engine, const char* name,
                                     float x, float y, float z);
int kokoro_engine_stop(KokoroEngine* engine, uint64_t handle);
int kokoro_engine_stop_all(KokoroEngine* engine);
int kokoro_engine_pause(KokoroEngine* engine, uint64_t handle);
int kokoro_engine_resume(KokoroEngine* engine, uint64_t handle);

int kokoro_engine_set_voice_volume(KokoroEngine* engine, uint64_t handle,
                                   float volume);
int kokoro_engine_set_voice_pitch(KokoroEngine* engine, uint64_t handle,
                                  float pitch);
int kokoro_engine_set_voice_position(KokoroEngine* engine, uint64_t handle,
                                     float x, float y, float z);

int kokoro_engine_create_emitter(KokoroEngine* engine, uint32_t* out_emitter_id);
int kokoro_engine_set_emitter_position(KokoroEngine* engine, uint32_t emitter_id,
                                       float x, float y, float z);
int kokoro_engine_set_listener(KokoroEngine* engine,
                               float px, float py, float pz,
                               float fx, float fy, float fz,
                               float ux, float uy, float uz);

/* Renders `frames` frames of interleaved f32 PCM (frames * channels samples). */
int kokoro_engine_render_interleaved(KokoroEngine* engine, float* out,
                                     uint32_t frames);

int kokoro_engine_stats(KokoroEngine* engine, KokoroStats* out_stats);
void kokoro_engine_maintain(KokoroEngine* engine);
double kokoro_engine_audio_time_seconds(KokoroEngine* engine);

#ifdef __cplusplus
}
#endif

#endif /* KOKORO_H */
