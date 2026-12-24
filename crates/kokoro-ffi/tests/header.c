#include "kokoro.h"
#include <assert.h>
#include <string.h>

int main(void) {
    KokoroEngineConfig config = kokoro_engine_config_default();
    assert(config.channels == 2 && config.sample_rate == 48000);
    KokoroEngine* engine = kokoro_engine_create_with_effect_limits(&config, 1, 2);
    assert(engine != NULL);
    uint64_t asset = 0, event = 0;
    assert(kokoro_engine_load_asset_file(engine, "testdata/tone_440_1s.wav", &asset) == KOKORO_OK);
    KokoroEventDesc desc;
    memset(&desc, 0, sizeof(desc));
    desc.name = "C.Header";
    desc.clip_count = 1;
    desc.asset_ids = &asset;
    desc.volume = desc.pitch = 1.0f;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_OK);
    uint64_t replacement = 0;
    assert(kokoro_engine_replace_event(engine, &desc, &replacement) == KOKORO_OK);
    assert(replacement == event);
    assert(kokoro_engine_unload_asset(engine, asset) == KOKORO_OK);
    uint64_t voice = kokoro_engine_play_event(engine, desc.name);
    assert(voice != 0 && kokoro_last_handle_error() == KOKORO_OK);
    float pcm[512];
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    KokoroStats stats;
    memset(&stats, 0, sizeof(stats));
    assert(kokoro_engine_stats(engine, &stats) == KOKORO_OK);
    assert(stats.total_plays == 1 && stats.sample_position == 256);
    assert(kokoro_engine_stop_with_fade(engine, voice, 0.0f) == KOKORO_OK);
    assert(kokoro_engine_add_gain_effect(engine, 0, 1.0f) == KOKORO_OK);
    assert(kokoro_engine_add_gain_effect(engine, 0, 1.0f) == KOKORO_ERR_CAPACITY);
    uint32_t emitter = 0;
    assert(kokoro_engine_create_emitter(engine, &emitter) == KOKORO_OK);
    assert(kokoro_engine_destroy_emitter(engine, emitter) == KOKORO_OK);
    kokoro_engine_destroy(engine);
    return 0;
}
