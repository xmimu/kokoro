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
    uint64_t object = kokoro_engine_create_audio_object(engine);
    assert(object && kokoro_engine_set_object_switch(engine, object, "Floor", "Stone") == KOKORO_OK);
    assert(kokoro_engine_set_object_rtpc(engine, object, "Speed", 0.5f) == KOKORO_OK);
    uint64_t instance = kokoro_engine_post_event(engine, desc.name, object, 0, &voice);
    assert(instance && voice);
    assert(kokoro_engine_set_user_volume(engine, 0, 0.5f) == KOKORO_OK);
    uint64_t mix = kokoro_engine_push_mix_state(engine, 0, -6.0f, 0.0f);
    assert(mix && kokoro_engine_set_mix_weight(engine, mix, 0.5f, 0.0f) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    float peak, rms;
    assert(kokoro_engine_bus_meter(engine, 0, &peak, &rms) == KOKORO_OK && peak >= rms && rms > 0.0f);
    KokoroBlockStats block;
    assert(kokoro_engine_block_stats(engine, &block) == KOKORO_OK);
    assert(block.block_number > 0 && block.stats.active_voices >= block.scheduled_voices);
    assert(kokoro_engine_clear_object_switch(engine, object, "Floor") == KOKORO_OK);
    assert(kokoro_engine_clear_object_rtpc(engine, object, "Speed") == KOKORO_OK);
    assert(kokoro_engine_clear_instance_parameter(engine, instance, "Speed") == KOKORO_OK);
    assert(kokoro_engine_pop_mix_state(engine, mix, 5.0f) == KOKORO_OK);
    assert(kokoro_engine_stop_instance(engine, instance) == KOKORO_OK);
    assert(kokoro_engine_destroy_audio_object(engine, object) == KOKORO_OK);
    kokoro_engine_destroy(engine);
    return 0;
}
