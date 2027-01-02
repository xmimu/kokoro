/*
 * Kokoro audio middleware - C ABI
 *
 * The host creates an engine, loads assets, registers events and drives
 * rendering explicitly with kokoro_engine_render_interleaved(). The rendered
 * PCM (interleaved f32) can be sent to any audio API or written to disk.
 *
 * Status functions return KOKORO_OK (0) on success and a negative error code
 * on failure. Render and poll functions can also return positive counts/status.
 * Required strings: NULL returns KOKORO_ERR_NULL, invalid UTF-8 returns
 * KOKORO_ERR_UTF8. Optional extensions may be NULL. Functions returning a
 * handle/pointer return 0/NULL on failure.
 * Control calls may run concurrently with rendering and other control calls.
 * Only one render call may be active; concurrent render calls return BUSY.
 * Stop/join every caller before destroy. Never destroy concurrently with any call.
 * Successful command submission is not a guarantee that a voice was admitted.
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
#define KOKORO_ERR_BUSY (-6)
#define KOKORO_ERR_QUEUE_FULL (-7)
#define KOKORO_ERR_CAPACITY (-8)
#define KOKORO_ERR_CLOSED (-9)
#define KOKORO_ERR_BUDGET (-10)

/* Synchronous offline mono/stereo analysis. sample_count counts individual
 * interleaved floats, not frames. Pass 8000..384000 Hz. No engine needed.
 * dB floor is -120. If gated_windows == 0, do not normalize by loudness.
 * On error the output is unchanged. Do not call in the audio callback. */
typedef struct KokoroProgrammeMeter {
    float integrated_lufs, true_peak, true_peak_dbtp;
    size_t windows, absolute_windows, gated_windows;
} KokoroProgrammeMeter;
int32_t kokoro_analyze_programme(const float *pcm, size_t sample_count,
                                 uint32_t sample_rate, uint16_t channels,
                                 KokoroProgrammeMeter *out);

/* Asynchronous asset load is still pending. */
#define KOKORO_LOAD_PENDING 1

/* Instance status codes returned by kokoro_engine_instance_status(). */
#define KOKORO_INSTANCE_SUBMITTED 0
#define KOKORO_INSTANCE_SCHEDULED 1
#define KOKORO_INSTANCE_PLAYING 2
#define KOKORO_INSTANCE_FINISHED 3
#define KOKORO_INSTANCE_STOLEN 4
#define KOKORO_INSTANCE_REJECTED 5
#define KOKORO_INSTANCE_CANCELLED 6

#define KOKORO_MASTER_BUS 0

typedef struct KokoroEngine KokoroEngine;

#define KOKORO_TRANSITION_NONE 0u
#define KOKORO_TRANSITION_BELOW_THRESHOLD 1u
#define KOKORO_TRANSITION_OVER_LIMIT 2u
#define KOKORO_TRANSITION_RADIUS 3u
#define KOKORO_TRANSITION_HOST_CONTROL 4u
#define KOKORO_TRANSITION_RECOVERED 5u
#define KOKORO_TRANSITION_RADIUS_BUDGET 6u

#define KOKORO_VOICE_DEFERRED 17u
#define KOKORO_REASON_MUSIC_BUDGET 13u
#define KOKORO_REASON_NOT_READY 14u
#define KOKORO_REASON_STOPPED 15u
#define KOKORO_REASON_SUPERSEDED 16u

/* Extra kind values when playback diagnostics are enabled. */
#define KOKORO_VOICE_STREAM_WAITING 11u
#define KOKORO_VOICE_STREAM_STARVED 12u
#define KOKORO_VOICE_STREAM_READY 13u
#define KOKORO_VOICE_STREAM_WAIT_CANCELLED 14u
#define KOKORO_VOICE_ROUTE_MUTED 15u
#define KOKORO_VOICE_ROUTE_RESTORED 16u

/* Enlarged in 0.7. Rebuild all callers with this header before polling. */
typedef struct KokoroVoiceEvent {
    uint64_t handle;
    /* 0 started, 1 rejected, 2 finished, 3 stolen, 4 effect added,
       5 effect rejected, 6 stream failed, 7 scheduled, 8 cancelled before admission,
       9 virtualized, 10 realized, 11..17 see KOKORO_VOICE_* above. */
    uint32_t kind;
    /* 0 none, 1 conditions, 2 cooldown, 3 concurrency, 4 priority,
       5 source unavailable, 6 unknown voice, 7 effect capacity,
       8 schedule capacity, 9 missed start, 10 logical capacity,
       11 below threshold, 12 radius work budget exhausted, 13..16 see KOKORO_REASON_*. */
    uint32_t reason;
    uint64_t instance_id; /* 0 when not submitted as an instance. */
    uint64_t object_id;
    uint64_t event_id;
    uint64_t asset_id; /* 0 if no clip was selected. */
    uint64_t asset_revision;
    uint64_t requested_sample; /* Original target before applying the late policy. */
    uint64_t sample_position; /* Actual frame of this notification. */
    uint32_t bus_id; /* UINT32_MAX if unknown. */
    uint32_t transition; /* KOKORO_TRANSITION_* */
    uint32_t has_requested_sample; /* 1 for scheduled starts, including frame 0. */
    uint64_t session_id, sequence; /* Correlate copies across subscribers. */
    /* Music only. A nonzero sync_group marks target_sample as valid, even at 0. */
    uint64_t parent_id, sync_group, target_sample;
} KokoroVoiceEvent;

#define KOKORO_MUSIC_LAYER 0u
#define KOKORO_MUSIC_SEGMENT 1u
#define KOKORO_MUSIC_STINGER 2u
#define KOKORO_GRID_EXACT 0u
#define KOKORO_GRID_BEAT 1u
#define KOKORO_GRID_BAR 2u

typedef struct KokoroTempoPoint {
    uint64_t beat;
    double bpm;
    uint32_t beats_per_bar;
} KokoroTempoPoint;
typedef struct KokoroMusicTrack {
    const char *event;
    float gain;
    const char *parameter; /* NULL for constant gain */
    float silent_at, full_at;
} KokoroMusicTrack;
typedef struct KokoroMusicCue {
    const KokoroMusicTrack *tracks;
    uint32_t track_count, role, crossfade_frames, grid, retries;
    uint64_t at; /* Absolute engine frame, inclusive. Retries 0..16, exact requires 0. */
} KokoroMusicCue;
typedef struct KokoroMusicGroup {
    uint64_t parent, sync_group, target_sample;
} KokoroMusicGroup;
typedef struct KokoroMusicChild {
    uint64_t instance, voice;
} KokoroMusicChild;
/* Points start at beat 0. All strings/arrays borrowed for the call.
   out is required. children is NULL or writable for cue->track_count entries.
   Outputs remain unchanged on error. Stop or query the parent via instance APIs. */
int kokoro_engine_post_music(KokoroEngine*, uint64_t object, uint64_t origin,
    const KokoroTempoPoint *points, uint32_t count, const KokoroMusicCue *cue,
    KokoroMusicGroup *out, KokoroMusicChild *children);
int kokoro_engine_schedule_music(KokoroEngine*, uint64_t parent, const KokoroMusicCue *cue,
    KokoroMusicGroup *out, KokoroMusicChild *children);

typedef struct KokoroDiagnostics {
    uint64_t dropped_notifications;
    uint64_t stream_underruns;
    uint64_t session_id, dropped_details, filtered_logs, merged_logs;
    uint64_t dropped_logs, full_log_keys, busy_logs, pending_logs;
} KokoroDiagnostics;

#define KOKORO_LOG_OFF 0u
#define KOKORO_LOG_ERROR 1u
#define KOKORO_LOG_WARN 2u
#define KOKORO_LOG_INFO 3u
#define KOKORO_LOG_DEBUG 4u
#define KOKORO_LOG_TRACE 5u
#define KOKORO_LOG_ENGINE 1u
#define KOKORO_LOG_DEVICE 2u
#define KOKORO_LOG_ASSET 4u
#define KOKORO_LOG_BANK 8u
#define KOKORO_LOG_STREAMING 16u
#define KOKORO_LOG_MIXING 32u
#define KOKORO_LOG_SPATIAL 64u
#define KOKORO_LOG_MUSIC 128u
#define KOKORO_LOG_ALL 255u

#define KOKORO_LOG_ENGINE_STARTED 1001u
#define KOKORO_LOG_ENGINE_STOPPED 1002u
#define KOKORO_LOG_COMMAND_QUEUE_FULL 1003u
#define KOKORO_LOG_TRACE_EXPORT_FAILED 1004u
#define KOKORO_LOG_HOST_OPERATION_FAILED 1005u
#define KOKORO_LOG_DEVICE_FAILED 2001u
#define KOKORO_LOG_ASSET_LOAD_FAILED 3001u
#define KOKORO_LOG_ASSET_LOADED 3002u
#define KOKORO_LOG_BANK_INVALID 4001u
#define KOKORO_LOG_BANK_COMMIT_FAILED 4002u
#define KOKORO_LOG_BANK_PUBLISHED 4003u
#define KOKORO_LOG_CONCURRENCY_TIGHTENED 4004u
#define KOKORO_LOG_STREAM_UNDERRUN 5001u
#define KOKORO_LOG_STREAM_FAILED 5002u
#define KOKORO_LOG_MIX_LAYER_CHANGED 6001u
#define KOKORO_LOG_SPATIAL_FALLBACK 7001u
#define KOKORO_LOG_MUSIC_INVALID 8001u
#define KOKORO_LOG_SELECTOR_RESOLVED 1006u
#define KOKORO_LOG_PARAMETER_CHANGED 1007u

typedef struct KokoroLogRecord {
    uint64_t session_id, elapsed_ms, count; /* Host time, occurrences in this row. */
    uint32_t code, level, category, clip, summary; /* UINT32_MAX if clip unknown. */
    char resource[193], field[193], message[193]; /* Inline, NUL-terminated UTF-8. */
} KokoroLogRecord;

typedef void (*KokoroLogCallback)(void* context, const KokoroLogRecord* rows, uint32_t count);
typedef struct KokoroTraceStats {
    uint64_t pending, dropped, dropped_details, capacity, detail_capacity;
} KokoroTraceStats;

typedef struct KokoroEngineConfig {
    uint32_t sample_rate;     /* Output sample rate in Hz (e.g. 48000). */
    uint16_t channels;        /* 1 (mono) or 2 (stereo). */
    uint32_t max_block_size;  /* Maximum internal block size in frames. */
    uint32_t max_voices;      /* Real slots. Managed pending plays count toward max_logical_voices. */
    uint32_t max_buses;       /* Maximum mixer buses including master. */
    uint32_t max_emitters;    /* Maximum spatial emitters. */
    uint32_t max_commands;    /* Ordinary capacity, excluding lifecycle reserve. */
    uint32_t max_sends_per_bus; /* Maximum send routes per bus. */
    uint32_t max_parameters;   /* Maximum global parameter slots. */
    uint32_t max_selectors;    /* Selector keys per global, object or submission scope. */
    uint32_t max_event_states;/* Maximum per-event runtime states. */
    uint32_t log_level, log_categories; /* Defaults: WARN, ALL. */
} KokoroEngineConfig;

#define KOKORO_SELECTOR_INHERITED 0u
#define KOKORO_SELECTOR_GLOBAL_ONLY 1u
/* All conditions on a clip must match. Names and values are 1..32 UTF-8 bytes. */
typedef struct KokoroSelectorRequirement {
    uint32_t clip_index; /* zero based */
    uint32_t scope;      /* KOKORO_SELECTOR_* */
    const char* name;
    const char* value;
} KokoroSelectorRequirement;
typedef struct KokoroParameterMapping {
    const char* parameter;    /* parameter name, UTF-8. */
    uint32_t target;          /* 0 = gain, 1 = pitch, 2 = pan. */
    float input_min;
    float input_max;
    float output_min;
    float output_max;
    uint32_t curve, steps;
    float exponent, start_slope, end_slope;
    uint32_t mode;
    float smoothing_ms;
    int16_t priority;
} KokoroParameterMapping;
typedef struct KokoroParameterChange { const char* name; float value; bool clear; } KokoroParameterChange;
/* Scope 0 event, 1 object, 2 instance. Curve and mode as for bus parameter mappings. */
int kokoro_engine_set_parameters(KokoroEngine*, uint32_t scope, uint64_t id, const KokoroParameterChange*, uint32_t count);

/* Event defaults to AUTO. INHERIT is valid only for play and voice overrides.
   Binaural processing requires a positioned voice and global enablement.
   PAN uses no binaural slot. Other profiles respect priority and slot limits.
   LOW/MEDIUM refresh moving HRIRs about every 20/10 ms, HIGH on each change.
   AUTO uses HIGH or follows adaptive load. Without a bank, HRTF uses the
   parametric model. A parametric request exceeding the tap budget uses pan. */
#define KOKORO_SPATIAL_INHERIT (-1)
#define KOKORO_SPATIAL_AUTO 0
#define KOKORO_SPATIAL_PAN 1
#define KOKORO_SPATIAL_PARAMETRIC 2
#define KOKORO_SPATIAL_HRTF_LOW 3
#define KOKORO_SPATIAL_HRTF_MEDIUM 4
#define KOKORO_SPATIAL_HRTF_HIGH 5

/* Layout changed. Rebuild callers and zero-initialize before filling fields. */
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
    uint32_t selection_mode;   /* 0 single, 1 random, 2 weighted, 3 sequential, 4 shuffle. */
    uint32_t loop_mode;        /* 0 = once, 1 = loop. */
    uint32_t priority;         /* Voice priority 0..255. */
    uint32_t max_instances;    /* Max concurrent instances; 0 = unlimited. */
    uint32_t concurrency_mode; /* 0 = reject, 1 = steal oldest. */
    uint32_t spatial_enabled;  /* Non-zero enables 3D spatialization. */
    int32_t spatial_profile;   /* KOKORO_SPATIAL_AUTO through KOKORO_SPATIAL_HRTF_HIGH. */
    float fade_in_ms;          /* Fade-in time in ms. */
    float fade_out_ms;         /* Default fade-out time in ms. */
    float volume_randomization;/* Volume randomization in [0, 1]. */
    float pitch_randomization; /* Pitch randomization in semitones. */
    float cooldown_ms;         /* Minimum time between accepted plays. */
    const uint64_t* clip_loop_starts; /* Optional per-clip loop starts. */
    const uint64_t* clip_loop_ends;   /* Optional per-clip loop ends (0 = end). */
    uint32_t parameter_mapping_count;
    const KokoroParameterMapping* parameter_mappings;
    uint32_t selector_requirement_count;
    const KokoroSelectorRequirement* selector_requirements;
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

/* Additional block counters without changing the legacy KokoroStats layout.
   Legacy render slots = stats.active_voices - scheduled_voices. Managed
   active_voices also includes virtual voices; use KokoroVoiceManagementStats.real_voices. */
typedef struct KokoroBlockStats {
    KokoroStats stats;
    uint64_t block_number;
    uint64_t late_plays;
    uint32_t scheduled_voices;
} KokoroBlockStats;
int kokoro_engine_block_stats(KokoroEngine* engine, KokoroBlockStats* out_stats);

KokoroEngineConfig kokoro_engine_config_default(void);
/* Per-thread status of the latest play, schedule or async-load call (0 on success). */
int kokoro_last_handle_error(void);

KokoroEngine* kokoro_engine_create(const KokoroEngineConfig* config);
KokoroEngine* kokoro_engine_create_with_effect_limits(const KokoroEngineConfig* config,
                                                    uint32_t per_bus, uint32_t per_voice);
void kokoro_engine_destroy(KokoroEngine* engine);
/* New handle-returning calls below set kokoro_last_handle_error as well. */
uint64_t kokoro_engine_create_audio_object(KokoroEngine* engine);
int kokoro_engine_destroy_audio_object(KokoroEngine* engine, uint64_t object);
int kokoro_engine_set_object_selector(KokoroEngine* engine, uint64_t object, const char* name, const char* value);
int kokoro_engine_set_object_importance(KokoroEngine* engine, uint64_t object, int16_t bias);
int kokoro_engine_set_object_parameter(KokoroEngine* engine, uint64_t object, const char* name, float value);
int kokoro_engine_clear_object_selector(KokoroEngine* engine, uint64_t object, const char* name);
int kokoro_engine_clear_object_parameter(KokoroEngine* engine, uint64_t object, const char* name);
typedef struct KokoroSelectorValue { const char* name; const char* value; } KokoroSelectorValue;
typedef struct KokoroParameterValue { const char* name; float value; } KokoroParameterValue;
typedef struct KokoroEventParameters {
    uint32_t selector_count;
    const KokoroSelectorValue* selectors;
    uint32_t parameter_count;
    const KokoroParameterValue* parameters;
} KokoroEventParameters;
/* Inputs are optional for both calls. Each array must hold count entries with unique
   names. Pointers and UTF-8 strings are borrowed only for the duration of the call.
   Selectors are resolved at submission. Parameters initialize instance overrides.
   Returns an instance ID. emitter=0 for non-spatial, out_voice may be NULL. */
uint64_t kokoro_engine_post_event(KokoroEngine* engine, const char* name, uint64_t object, uint32_t emitter,
    const KokoroEventParameters* inputs, uint64_t* out_voice);
/* Returns a queryable instance ID, 0 on error. Uses the same policy numbers as schedule_event_with_policy. */
uint64_t kokoro_engine_schedule_instance(KokoroEngine* engine, const char* name, uint64_t object,
    uint32_t emitter, uint64_t at, uint32_t policy, uint64_t grid,
    const KokoroEventParameters* inputs, uint64_t* out_voice);
int kokoro_engine_set_instance_parameter(KokoroEngine* engine, uint64_t instance, const char* name, float value);
int kokoro_engine_clear_instance_parameter(KokoroEngine* engine, uint64_t instance, const char* name);
int kokoro_engine_stop_instance(KokoroEngine* engine, uint64_t instance);
/* Returns KOKORO_ERR_INVALID for an unknown or evicted instance. out_reason
   may be NULL; 0 means none, otherwise the KokoroVoiceEvent reason code. */
int kokoro_engine_instance_status(KokoroEngine* engine, uint64_t instance, uint32_t* out_state, uint32_t* out_reason);
/* policy: 0 immediate, 1 skip, 2 catch up (decoded), 3 next grid (grid > 0). */
uint64_t kokoro_engine_schedule_event_with_policy(KokoroEngine* engine, const char* name, uint64_t at, uint32_t policy, uint64_t grid);
int kokoro_engine_set_user_volume(KokoroEngine* engine, uint32_t bus, float gain);
/* Absolute faders. Use set_mix_layer_weight / pop_mix_layer on the returned handle. */
uint64_t kokoro_engine_push_snapshot(KokoroEngine* engine, const char* name, int32_t priority, float weight, float fade_ms);
/* Momentary LUFS and last-block linear interpolated peak. */
int32_t kokoro_engine_master_levels(KokoroEngine* engine, float* lufs, float* peak);
int32_t kokoro_engine_add_lookahead_limiter(KokoroEngine* engine, uint32_t bus, float threshold, uint16_t frames);
/* Linked 16x detector. Fixed linear ceiling 0.01..1, total latency in frames.
 * out_index is required and written only on success. */
#define KOKORO_MIN_TRUE_PEAK_FRAMES 70u
int32_t kokoro_engine_add_true_peak_limiter(KokoroEngine* engine, uint32_t bus,
        float ceiling, uint16_t frames, uint32_t* out_index);
uint64_t kokoro_engine_push_mix_layer(KokoroEngine* engine, uint32_t bus, float db, float fade_ms);
int kokoro_engine_set_mix_layer_weight(KokoroEngine* engine, uint64_t layer, float weight, float fade_ms);
int kokoro_engine_pop_mix_layer(KokoroEngine* engine, uint64_t layer, float fade_ms);
int kokoro_engine_bus_meter(KokoroEngine* engine, uint32_t bus, float* peak, float* rms);
int kokoro_engine_set_attenuation_position(KokoroEngine* engine, bool enabled, float x, float y, float z);
/* File caches use canonical paths. Byte loads and reloads use a separate key
 * namespace. All modes replace non-finite PCM with zero before resampling.
 * Registered events keep their original clips until explicitly replaced. */
uint64_t kokoro_engine_reload_asset_bytes(KokoroEngine* engine, const char* key, const uint8_t* data, size_t len, const char* extension, bool streaming);
int kokoro_engine_unload_asset(KokoroEngine* engine, uint64_t asset_id);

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
int kokoro_engine_replace_event(KokoroEngine* engine, const KokoroEventDesc* desc,
                                uint64_t* out_event_id);
int kokoro_engine_register_event_with_voice_group(KokoroEngine* engine,
                                                  const KokoroEventDesc* desc,
                                                  uint32_t voice_group,
                                                  bool has_voice_group,
                                                  uint64_t* out_event_id);

uint64_t kokoro_engine_play_event(KokoroEngine* engine, const char* name);
uint64_t kokoro_engine_play_event_at(KokoroEngine* engine, const char* name,
                                     float x, float y, float z);
/* Position and initial override are submitted together. Returns 0 on failure,
   see kokoro_last_handle_error(). Other play calls inherit the event profile. */
uint64_t kokoro_engine_play_event_at_with_profile(KokoroEngine* engine, const char* name,
                                                  float x, float y, float z, int32_t profile);
/* Pass a nonzero voice handle. KOKORO_SPATIAL_INHERIT restores its original
   event profile. Stale handles have no effect. */
int kokoro_engine_set_voice_spatial_profile(KokoroEngine* engine, uint64_t handle, int32_t profile);
int kokoro_engine_stop(KokoroEngine* engine, uint64_t handle);
int kokoro_engine_stop_with_fade(KokoroEngine* engine, uint64_t handle, float fade_ms);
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
int kokoro_engine_destroy_emitter(KokoroEngine* engine, uint32_t emitter_id);
int kokoro_engine_set_emitter_position(KokoroEngine* engine, uint32_t emitter_id,
                                       float x, float y, float z);
int kokoro_engine_set_listener(KokoroEngine* engine,
                               float px, float py, float pz,
                               float fx, float fy, float fz,
                               float ux, float uy, float uz);

int kokoro_engine_add_gain_effect(KokoroEngine* engine, uint32_t bus_id, float gain);
/* One zero-latency bus slot, 1..8 ordered bands. Runtime keys are
 * b1.frequency, b1.q, b1.gain_db, ... under effect "parametric_eq". */
enum { KOKORO_EQ_PEAK = 0, KOKORO_EQ_LOW_SHELF = 1, KOKORO_EQ_HIGH_SHELF = 2 };
typedef struct KokoroEqBand {
    uint32_t kind;
    float frequency, q, gain_db; /* 20..20000 Hz, 0.1..12, -24..24 dB */
} KokoroEqBand;
int kokoro_engine_add_eq_effect(KokoroEngine*, uint32_t bus, const KokoroEqBand*, uint32_t count);
int kokoro_engine_add_lowpass_effect(KokoroEngine* engine, uint32_t bus_id, float frequency, float q);
int kokoro_engine_add_highpass_effect(KokoroEngine* engine, uint32_t bus_id, float frequency, float q);
int kokoro_engine_add_delay_effect(KokoroEngine* engine, uint32_t bus_id, float delay_ms, float feedback, float mix);
int kokoro_engine_add_limiter_effect(KokoroEngine* engine, uint32_t bus_id, float threshold);
int kokoro_engine_add_compressor_effect(KokoroEngine* engine, uint32_t bus_id,
                                        float threshold_db, float ratio,
                                        float attack_ms, float release_ms);
int kokoro_engine_add_reverb_effect(KokoroEngine* engine, uint32_t bus_id,
                                    float room_size, float damping, float wet,
                                    float dry, float width);
int kokoro_engine_add_chorus_effect(KokoroEngine* engine, uint32_t bus_id,
                                    float rate_hz, float depth_ms, float delay_ms,
                                    float mix);
int kokoro_engine_set_bus_effect_param(KokoroEngine* engine, uint32_t bus_id,
                                       const char* effect_name, const char* param_name,
                                       float value);
int kokoro_engine_set_bus_effect_param_at(KokoroEngine* engine, uint32_t bus_id,
                                          uint32_t index, const char* param_name, float value);

typedef struct KokoroSidechain {
    uint32_t source, detector; /* 0 peak, 1 exponential RMS */
    float window_ms;
    uint32_t mode; /* 0 compression, 1 ducking */
    float ratio_or_depth_db, threshold_db, attack_ms, hold_ms, release_ms;
} KokoroSidechain;
/* NULL disconnects this target's key. */
int kokoro_engine_set_sidechain(KokoroEngine*, uint32_t target, const KokoroSidechain* key);
int kokoro_engine_set_parameter(KokoroEngine* engine, const char* name, float value);
int kokoro_engine_set_selector(KokoroEngine* engine, const char* name, const char* value);
int kokoro_engine_clear_selector(KokoroEngine* engine, const char* name);

int kokoro_engine_set_bus_send(KokoroEngine* engine, uint32_t source_bus,
                               uint32_t target_bus, float gain);
int kokoro_engine_remove_bus_send(KokoroEngine* engine, uint32_t source_bus, uint32_t target_bus);
int kokoro_engine_save_snapshot(KokoroEngine* engine, const char* name);
int kokoro_engine_apply_snapshot(KokoroEngine* engine, const char* name);
int kokoro_engine_remove_snapshot(KokoroEngine* engine, const char* name);

uint64_t kokoro_engine_schedule_event(KokoroEngine* engine, const char* name,
                                      uint64_t at_sample);
/* Legacy Seek needs a spare session. Managed Seek closes before reopening;
   call maintain regularly. Successful submission can be superseded by Stop. */
int kokoro_engine_seek_voice(KokoroEngine* engine, uint64_t voice, float position_seconds);

int kokoro_engine_add_voice_gain_effect(KokoroEngine* engine, uint64_t voice, float gain);
int kokoro_engine_add_voice_lowpass_effect(KokoroEngine* engine, uint64_t voice,
                                           float frequency, float q);
int kokoro_engine_add_voice_highpass_effect(KokoroEngine* engine, uint64_t voice,
                                            float frequency, float q);
int kokoro_engine_add_voice_delay_effect(KokoroEngine* engine, uint64_t voice,
                                         float delay_ms, float feedback, float mix);
int kokoro_engine_add_voice_limiter_effect(KokoroEngine* engine, uint64_t voice,
                                           float threshold);
int kokoro_engine_add_voice_compressor_effect(KokoroEngine* engine, uint64_t voice,
                                              float threshold_db, float ratio,
                                              float attack_ms, float release_ms);
int kokoro_engine_add_voice_reverb_effect(KokoroEngine* engine, uint64_t voice,
                                          float room_size, float damping, float wet,
                                          float dry, float width);
int kokoro_engine_add_voice_chorus_effect(KokoroEngine* engine, uint64_t voice,
                                          float rate_hz, float depth_ms, float delay_ms,
                                          float mix);

int kokoro_engine_load_asset_file_streaming(KokoroEngine* engine, const char* path,
                                            uint64_t* out_asset_id);
int kokoro_engine_load_asset_bytes_streaming(KokoroEngine* engine, const char* key,
                                             const uint8_t* data, size_t len,
                                             const char* extension,
                                             uint64_t* out_asset_id);

uint64_t kokoro_engine_load_asset_file_async(KokoroEngine* engine, const char* path);
uint64_t kokoro_engine_load_asset_bytes_async(KokoroEngine* engine, const char* key,
                                              const uint8_t* data, size_t len,
                                              const char* extension);
int kokoro_engine_poll_asset_load(KokoroEngine* engine, uint64_t handle,
                                   uint64_t* out_asset_id);
int kokoro_engine_cancel_asset_load(KokoroEngine* engine, uint64_t handle);

void kokoro_engine_set_memory_budget(KokoroEngine* engine, int64_t budget_bytes);
uint64_t kokoro_engine_memory_usage_bytes(KokoroEngine* engine);

/* Returns frames written, or a negative error. Output must be exclusively writable
   and aligned for frames * channels floats; initial contents may be uninitialized. */
int kokoro_engine_render_interleaved(KokoroEngine* engine, float* out,
                                     uint32_t frames);

int kokoro_engine_stats(KokoroEngine* engine, KokoroStats* out_stats);
/* Poll: 1 = event, 0 = empty, negative = error. Only writes on success.
   out_event must point to writable storage for the full KokoroVoiceEvent. */
int kokoro_engine_poll_voice_event(KokoroEngine* engine, KokoroVoiceEvent* out_event);
/* Off by default. Stream and route details have a separate bounded source ring. */
int kokoro_engine_set_playback_diagnostics(KokoroEngine* engine, bool enabled);
int kokoro_engine_diagnostics(KokoroEngine* engine, KokoroDiagnostics* out_diagnostics);
/* Host thread only. Use config_default before creation. Changing filters only
   affects future records. Flush closes rate-limit windows without invoking user code.
   read_logs and process_logs drain the same log queue. Returns count or negative
   error. A zero-capacity output may be NULL. All other outputs must be aligned,
   writable for the requested count and must not overlap the engine. */
int kokoro_engine_set_log_filter(KokoroEngine*, uint32_t level, uint32_t categories);
int kokoro_engine_flush_logs(KokoroEngine*);
int kokoro_engine_read_logs(KokoroEngine*, KokoroLogRecord* out, uint32_t capacity);
/* Only process_logs calls the callback, synchronously on its caller. The batch
   expires on return. Copy records to retain. No callback means no consumption.
   Do not unwind or destroy the engine inside the callback. Recursive processing
   or registration changes during delivery return KOKORO_ERR_BUSY. Stop pumps,
   unregister with NULL, then release context and finally destroy the engine. */
int kokoro_engine_set_log_callback(KokoroEngine*, KokoroLogCallback, void* context);
int kokoro_engine_process_logs(KokoroEngine*, uint32_t budget);
/* Up to 8 independent subscriptions, capacity 1..65536 plus up to 256 detail
   records each. Start before playback. dispatch_traces returns rows distributed,
   read_trace returns rows copied to out. Both may return negative errors.
   Game polling also dispatches. ID 0 is valid only for game trace_stats. */
int kokoro_engine_subscribe_trace(KokoroEngine*, uint32_t capacity, uint64_t* id);
int kokoro_engine_unsubscribe_trace(KokoroEngine*, uint64_t id);
int kokoro_engine_dispatch_traces(KokoroEngine*, uint32_t budget);
int kokoro_engine_read_trace(KokoroEngine*, uint64_t id, KokoroVoiceEvent* out, uint32_t capacity);
int kokoro_engine_trace_stats(KokoroEngine*, uint64_t id, KokoroTraceStats* out);
void kokoro_engine_maintain(KokoroEngine* engine);
double kokoro_engine_audio_time_seconds(KokoroEngine* engine);

/* Additive Voice management API (0.4). Version 1 structures are layout-stable.
   Managed selection ranks real slots by priority then estimated audibility;
   equal scores keep voices that already hold a real slot. */
#define KOKORO_VOICE_MANAGEMENT_VERSION 1u

typedef struct KokoroVoiceGroupBudget {
    uint32_t id;
    uint32_t max_real_voices;
    float radius;             /* Used when max_within_radius > 0. */
    uint32_t max_within_radius; /* 0 disables the spatial neighborhood rule. */
    uint32_t reserved_real_voices; /* Reserved subset of max_real_voices. */
} KokoroVoiceGroupBudget;

typedef struct KokoroVoiceManagementConfig {
    uint32_t version;         /* Must be KOKORO_VOICE_MANAGEMENT_VERSION. */
    uint32_t size;            /* Must equal sizeof(KokoroVoiceManagementConfig). */
    uint32_t max_logical_voices;
    float virtualize_below_db;
    float realize_above_db;
    uint32_t group_count;
    const KokoroVoiceGroupBudget* groups;
    uint32_t radius_buckets;          /* 0 uses the default. */
    uint32_t radius_bucket_capacity;  /* 0 uses the default. */
    uint32_t max_radius_checks;       /* Per group per internal block. 0 uses the default. */
    float virtualize_fade_ms;
    float realize_fade_ms;
    float evaluation_interval_ms;
    uint32_t max_effect_memory_bytes; /* 0 uses the default 16 MiB. */
} KokoroVoiceManagementConfig;

typedef struct KokoroVoiceManagementStats {
    uint32_t version;
    uint32_t size;
    uint32_t real_voices;
    uint32_t virtual_voices;
    uint32_t scheduled_voices;
    uint32_t peak_real_voices;
    uint32_t peak_virtual_voices;
    uint64_t virtualizations;
    uint64_t realizations;
    uint64_t radius_checks;
    uint64_t radius_deferred;
    uint64_t radius_bucket_overflows;
    uint64_t source_frames_read; /* Output frames with source samples, excluding underruns and tails. */
    uint64_t rendered_voice_blocks;
    uint64_t dsp_calls;
    uint64_t resident_effect_bytes;
    uint32_t paused_voices;
    uint32_t draining_voices;
    uint32_t preparing_streams;
} KokoroVoiceManagementStats;

KokoroVoiceManagementConfig kokoro_voice_management_config_default(uint32_t max_logical_voices);
/* Uses default effect limits and legacy KokoroEngineConfig defaults when pointers are null.
   The management pointer is required. */
KokoroEngine* kokoro_engine_create_with_voice_management(const KokoroEngineConfig* config,
                                                          const KokoroVoiceManagementConfig* management);
int kokoro_engine_voice_management_stats(KokoroEngine* engine, KokoroVoiceManagementStats* out_stats);
bool kokoro_engine_voice_management_enabled(KokoroEngine* engine);
int kokoro_engine_set_voice_virtual(KokoroEngine* engine, uint64_t voice, bool virtualized);
int kokoro_engine_virtualize_voice(KokoroEngine* engine, uint64_t voice);
int kokoro_engine_realize_voice(KokoroEngine* engine, uint64_t voice);

#define KOKORO_EVENT_VOICE_POLICY_VERSION 1u
typedef struct KokoroEventVoicePolicy {
    uint32_t version;
    uint32_t size;
    uint32_t below_threshold; /* 0 Continue, 1 Kill (reject new quiet requests with reason 11),
                                 2 Virtualize, 3 KillIfFiniteElseVirtual. */
    uint32_t over_limit;      /* 1 Kill, 2 Virtualize, 3 KillIfFiniteElseVirtual. */
    uint32_t on_realize;      /* 0 Restart, 1 Resume, 2 PlayFromElapsedTime, 3 Auto. */
    uint32_t has_max_virtual_ms;
    float max_virtual_ms; /* Managed finite Restart/Resume requires a positive timeout and has_max_virtual_ms. */
} KokoroEventVoicePolicy;
KokoroEventVoicePolicy kokoro_event_voice_policy_default(void);
int kokoro_engine_register_event_with_voice_group_and_policy(
    KokoroEngine* engine, const KokoroEventDesc* desc,
    uint32_t voice_group, bool has_voice_group,
    const KokoroEventVoicePolicy* policy, uint64_t* out_event_id);
int kokoro_engine_replace_event_with_voice_group_and_policy(
    KokoroEngine* engine, const KokoroEventDesc* desc,
    uint32_t voice_group, bool has_voice_group,
    const KokoroEventVoicePolicy* policy, uint64_t* out_event_id);

/* Control-thread calls. Arrays must contain count initialized elements and
   remain readable through the call. NULL is allowed for empty arrays. */
#define KOKORO_BUS_FILTER_FREQUENCY 0u
#define KOKORO_BUS_FILTER_Q 1u
#define KOKORO_BUS_SEND_GAIN 2u
#define KOKORO_BUS_VOLUME 3u
typedef struct KokoroBusParameterTarget {
    uint32_t kind, bus, index_or_target; /* effect index, destination bus ID or 0 for volume */
} KokoroBusParameterTarget;
#define KOKORO_PARAMETER_LINEAR 0u
#define KOKORO_PARAMETER_DECIBELS 1u
#define KOKORO_PARAMETER_LOGARITHMIC 2u
#define KOKORO_PARAMETER_STEPPED 3u
#define KOKORO_PARAMETER_POWER 4u
#define KOKORO_PARAMETER_HERMITE 5u
#define KOKORO_PARAMETER_OVERRIDE 0u
#define KOKORO_PARAMETER_ADD 1u
#define KOKORO_PARAMETER_MULTIPLY 2u
/* Active global mappings resolve as (override or base + sum of offsets)
   times the product of multipliers. Clamp the final value to the target range:
   frequency 20..20000 Hz, Q 0.1..20, volume and send gain 0..16.
   OVERRIDE uses that range, ADD allows +/- its upper bound, MULTIPLY 0..16.
   The highest priority wins for override and, across modes, for smoothing.
   Ties favor the newest binding. Clearing the final mapping fades to base. */
typedef struct KokoroBusParameterMapping {
    const char* parameter; /* Global parameter name, 1..32 UTF-8 bytes. */
    KokoroBusParameterTarget target;
    float input_min, input_max; /* Finite, strictly increasing. */
    float output_min, output_max; /* May descend. LOGARITHMIC requires both positive. */
    uint32_t curve; /* DECIBELS: -120..24 dB for volume/send OVERRIDE or MULTIPLY. */
    uint32_t steps; /* STEPPED: 1..65535 intervals, rounded down. */
    float exponent; /* POWER: finite and positive. */
    float start_slope, end_slope; /* HERMITE: normalized, each 0..3. */
    uint32_t mode; /* OVERRIDE, ADD or MULTIPLY. */
    float smoothing_ms; /* 0..60000, 0 applies immediately. */
    int16_t priority;
} KokoroBusParameterMapping;
typedef struct KokoroBusSend {
    uint32_t source, target;
    float gain;
} KokoroBusSend;
/* Linear override with 5 ms smoothing. */
int kokoro_engine_bind_bus_parameter(KokoroEngine* engine, const char* name, KokoroBusParameterTarget target,
    float input_min, float input_max, float output_min, float output_max, int16_t priority);
/* Add or replace (parameter,target) pairs in order, atomically. Last duplicate
   wins. A count of zero is a no-op. The array and names are borrowed only here.
   Count limit: max_parameters * max_buses * (1 + 2*max_effects_per_bus + max_sends_per_bus). */
int kokoro_engine_bind_bus_parameters(KokoroEngine* engine, const KokoroBusParameterMapping* bindings, uint32_t count);
int kokoro_engine_unbind_bus_parameter(KokoroEngine* engine, const char* name, KokoroBusParameterTarget target);
int kokoro_engine_clear_parameter(KokoroEngine* engine, const char* name);
int kokoro_engine_set_bus_effect_bypass(KokoroEngine* engine, uint32_t bus, uint32_t index, bool bypass, float fade_ms);
/* Align inputs and bypass paths of this group. 0 disables; max 65536 frames. */
int kokoro_engine_set_bus_latency_compensation(KokoroEngine* engine, uint32_t bus, uint32_t max_frames);
#define KOKORO_RESAMPLE_LINEAR 0u
#define KOKORO_RESAMPLE_BALANCED 1u
#define KOKORO_RESAMPLE_HIGH 2u
int kokoro_engine_set_resampling_quality(KokoroEngine* engine, uint32_t quality);
/* Atomically replace the full set of post-fader sends; count=0 clears all. */
int kokoro_engine_replace_bus_sends(KokoroEngine* engine, const KokoroBusSend* sends, uint32_t count);

typedef struct KokoroSpatialListener {
    float position[3], forward[3], up[3], velocity[3], weight;
    uint32_t has_anchor; /* 0: camera position, 1: independent attenuation anchor */
    float anchor[3];
} KokoroSpatialListener;
/* Room IDs belong to the host. No path or malformed input returns ERR_INVALID. */
typedef struct KokoroPortal {
    uint32_t rooms[2]; float center[3], extent[3], open;
} KokoroPortal;
typedef struct KokoroPortalPath {
    uint32_t hops; float apparent[3], distance, excess_seconds, bands[3];
} KokoroPortalPath;
int32_t kokoro_portal_path(const KokoroPortal* portals, uint32_t count,
    uint32_t ear_room, const float ear[3], uint32_t source_room,
    const float source[3], KokoroPortalPath* out);
/* Control thread. Up to 32 frames, one optional panel per frame.
 * offset is world displacement from closed, parallel to one frame axis.
 * Keep the frame's open power at 1 for a door controlled by a panel. */
typedef struct KokoroSlidingPanel {
    uint32_t portal_index; float offset[3], transmission[3];
} KokoroSlidingPanel;
#define KOKORO_MAX_RAYS 32u
#define KOKORO_MAX_LAYERS 4u
typedef struct KokoroMaterialRay {
    uint32_t count; /* 0 means clear. One low/mid/high pressure triple per body. */
    float layers[KOKORO_MAX_LAYERS][3];
} KokoroMaterialRay;
typedef struct KokoroAcousticSolution {
    uint32_t hits; float blocked, transmission[3], gain[3], apparent[3], excess_seconds;
} KokoroAcousticSolution;
/* Supply 1..32 rays. Disconnected rooms still use direct transmission.
 * Publish blocked and transmission in KokoroPropagation. gain includes clear
 * rays. Errors leave out untouched. NULL arrays are valid only at count 0. */
int32_t kokoro_solve_propagation(const KokoroPortal* portals, uint32_t portal_count,
    const KokoroSlidingPanel* panels, uint32_t panel_count,
    const KokoroMaterialRay* rays, uint32_t ray_count, uint32_t ear_room,
    const float ear[3], uint32_t source_room, const float source[3],
    KokoroAcousticSolution* out);
typedef struct KokoroRoomBake {
    float size[3], source[3], ear[3], surfaces[6]; uint32_t order, rate;
} KokoroRoomBake;
/* Control thread. Return stereo sample count. Pass NULL, 0 to query capacity. */
int32_t kokoro_bake_room(const KokoroRoomBake* input, float* pcm, uint32_t capacity);

/* Listener regions. Box half extents or {radius,0,0}, blend in metres. */
typedef struct KokoroEnvironmentZone {
    uint32_t bus;
    float center[3], extent[3], blend, send;
    int32_t priority;
} KokoroEnvironmentZone;
int32_t kokoro_engine_set_environments(KokoroEngine* engine, const KokoroEnvironmentZone* zones, uint32_t count);
int32_t kokoro_engine_add_room_reverb(KokoroEngine* engine, uint32_t bus, float first_ms, float rt60, float damping, float early, float late);

typedef struct KokoroReverbZone {
    float center[3], inner_radius, outer_radius, send;
} KokoroReverbZone;
/* 1..4 listeners, meters and meters/second. One shared output. */
int kokoro_engine_set_listeners(KokoroEngine* engine, const KokoroSpatialListener* views, uint32_t count);
/* Source clock policy. Speed 1..20000 m/s, softening radius 0..100 m.
 * dominant_only=0 mixes Doppler by audible power, 1 uses the loudest view. */
int kokoro_engine_set_motion_config(KokoroEngine*, float speed_of_sound, float near_radius, uint32_t dominant_only);
enum { KOKORO_MOTION_NEAR=1, KOKORO_MOTION_CLIPPED=2, KOKORO_MOTION_OUTLIER=4 };
enum { KOKORO_REASON_REQUESTED=0, KOKORO_REASON_DISABLED=1, KOKORO_REASON_VOICE_BUDGET=2,
       KOKORO_REASON_TAP_BUDGET=3, KOKORO_REASON_ADAPTIVE=4, KOKORO_REASON_PARAMETRIC_BANK=5 };
typedef struct KokoroMotionSample {
    uint64_t voice, frame, render_ns;
    uint32_t frames;
    int32_t listener; /* dominant slot, -1 if inaudible */
    float distance, pitch; /* metres and target Doppler ratio */
    uint8_t requested, selected, reason, flags;
} KokoroMotionSample;
/* 0 disables the probe. Changes apply on the next render block. */
int kokoro_engine_probe_motion(KokoroEngine*, uint64_t voice);
/* Returns 1 on success, 0 if not available, negative on error. */
int kokoro_engine_motion_sample(KokoroEngine*, KokoroMotionSample* out);
int kokoro_engine_set_emitter_motion(KokoroEngine* engine, uint32_t id, float x, float y, float z, float vx, float vy, float vz);
/* Persistent world-space half-angle cone. NULL restores omnidirectional output. */
typedef struct KokoroDirectivity {
    float forward[3], inner_degrees, outer_degrees, outer_gain;
} KokoroDirectivity;
int kokoro_engine_set_emitter_directivity(KokoroEngine*, uint32_t id, const KokoroDirectivity* cone);
/* 0..12 dB/metre per band. All zeros disable absorption. */
int kokoro_engine_set_emitter_air_absorption(KokoroEngine*, uint32_t id, float low, float mid, float high);
typedef struct KokoroPropagation {
    uint64_t sample_frame;
    uint32_t valid_frames;
    float blocked, transmission[3]; /* linear, low/mid/high */
} KokoroPropagation;
int kokoro_engine_set_emitter_propagation(KokoroEngine*, uint32_t id, uint32_t slot, KokoroPropagation value);
int kokoro_engine_set_emitter_occlusion(KokoroEngine* engine, uint32_t id, uint32_t slot, uint64_t sample_frame, float amount);
/* 20 Hz through Nyquist. The unfiltered call clears the low-pass. */
int kokoro_engine_set_emitter_occlusion_filtered(KokoroEngine* engine, uint32_t id, uint32_t slot,
    uint64_t sample_frame, float amount, float cutoff_hz);
#define KOKORO_DEFAULT_BINAURAL_TAP_BUDGET 32768u
/* Stereo only. true uses the parametric model; false fades out either model.
   Budget in stereo tap pairs per frame across all real voice slots. If a bank's
   budget can also fit the parametric model, the longer of the two is reserved.
   This high-water mark resets after disabling and reclaiming all pools. */
int kokoro_engine_set_binaural(KokoroEngine* engine, bool enabled, uint32_t tap_budget);
typedef struct KokoroHrirDirection {
    float direction[3]; /* listener-local: +X right, +Y up, -Z front */
    uint32_t taps; /* 1..256 coefficients in each array */
    const float *left, *right;
} KokoroHrirDirection;
/* Copies 1..2048 responses at engine sample rate before returning. */
int kokoro_engine_set_hrir(KokoroEngine* engine, uint32_t sample_rate,
    const KokoroHrirDirection* points, uint32_t count, uint32_t tap_budget);
/* Requires the builtin-hrtf feature (otherwise ERR_INVALID). Uses bilinear
 * Viking T at 44100/48000 Hz (166/128 taps per ear), parametric at other rates.
 * Ship the CC BY 4.0 attribution and change notice
 * in kokoro-hrtf/THIRD_PARTY_NOTICES.txt. Disable with set_binaural(false). */
int kokoro_engine_enable_builtin_hrtf(KokoroEngine* engine, uint32_t tap_budget);
/* Positive priority-based limit. Overflow keeps playing with stereo panning.
   Full tap budget still required for overlapping fades and tails. */
int kokoro_engine_enable_builtin_hrtf_limited(KokoroEngine* engine, uint32_t tap_budget,
                                               uint32_t limit);
/* Opt in to measured rendering feedback. 1 <= min <= max <= real slots,
   target_percent is 10..90. The default/fixed functions do not time blocks. */
int kokoro_engine_enable_builtin_hrtf_adaptive(KokoroEngine* engine, uint32_t tap_budget,
                                                uint32_t min_voices, uint32_t max_voices,
                                                uint32_t target_percent);
typedef struct KokoroBinauralStats {
    uint32_t voice_limit;      /* next block, 0 when disabled */
    uint32_t target_percent;   /* 0 for a fixed limit */
    uint32_t render_permille;  /* 1000 = one audio period, 0 before first window */
} KokoroBinauralStats;
int kokoro_engine_binaural_stats(KokoroEngine* engine, KokoroBinauralStats* out);


/* Control thread only. Supply a complete .khrtf v1 file at the engine rate.
   The bytes are borrowed for this call only. Failure leaves the current mode active. */
int kokoro_engine_set_hrtf_bank(KokoroEngine* engine, const uint8_t* data,
    size_t len, uint32_t tap_budget);
#define KOKORO_HRTF_NEAREST 0u
#define KOKORO_HRTF_BILINEAR 1u
/* SPHERICAL needs a 3D hull enclosing the listener and spans unsampled caps. */
#define KOKORO_HRTF_SPHERICAL 2u
/* The short form above uses NEAREST. BILINEAR requires full azimuth rings. */
int kokoro_engine_set_hrtf_bank_ex(KokoroEngine* engine, const uint8_t* data,
    size_t len, uint32_t tap_budget, uint32_t interpolation);
/* Wet-only convolution, 1 or 2 interleaved channels at the engine sample
 * rate. sample_count counts floats. Both pointers are required. PCM is read
 * only during the call; the effect index is written only on success. */
#define KOKORO_CONVOLUTION_LATENCY 256u
#define KOKORO_MAX_CONVOLUTION_FRAMES 131072u
int32_t kokoro_engine_add_convolution_reverb(KokoroEngine* engine, uint32_t bus,
    const float* pcm, uint32_t sample_count, uint16_t channels, uint32_t sample_rate,
    uint32_t* out_index);

/* 0..8 zones, one pre-bus return. Empty array fades out sends. */
int kokoro_engine_set_reverb_zones(KokoroEngine* engine, uint32_t bus, const KokoroReverbZone* zones, uint32_t count);
typedef struct KokoroAttenuationPoint { float distance, gain; } KokoroAttenuationPoint;
typedef struct KokoroSpatialEvent {
    float min_distance, max_distance, gain;
    uint32_t point_count; /* 0..6 normalized interior points; endpoints (0,1), (1,0) implicit */
    const KokoroAttenuationPoint* points;
    uint32_t has_voice_group, voice_group;
    const KokoroEventVoicePolicy* policy; /* NULL selects default policy */
} KokoroSpatialEvent;
/* Applies the curve in place of desc->spatial_enabled's default model. */
int kokoro_engine_register_spatial_event(KokoroEngine* engine, const KokoroEventDesc* desc,
    const KokoroSpatialEvent* spatial, bool replace, uint64_t* out_event_id);

#ifdef __cplusplus
}
#endif

#endif /* KOKORO_H */
