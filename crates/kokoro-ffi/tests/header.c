#include "kokoro.h"
#include <assert.h>
#include <math.h>
#include <string.h>

static void check_nonfinite_pcm(bool streaming) {
    /* Mono IEEE float WAV with NaN, +Inf, -Inf and a valid 0.5 sample. */
    const uint8_t wav[] = {
        'R','I','F','F',52,0,0,0,'W','A','V','E','f','m','t',' ',
        16,0,0,0,3,0,1,0,128,187,0,0,0,238,2,0,4,0,32,0,
        'd','a','t','a',16,0,0,0,
        0,0,192,127, 0,0,128,127, 0,0,128,255, 0,0,0,63
    };
    KokoroEngineConfig config = kokoro_engine_config_default();
    config.channels = 1;
    KokoroEngine* engine = kokoro_engine_create(&config);
    assert(engine);
    assert(kokoro_engine_add_lowpass_effect(engine, 0, 1000.0f, 0.707f) == KOKORO_OK);
    uint64_t asset = 0, event = 0;
    int status = (streaming ? kokoro_engine_load_asset_bytes_streaming : kokoro_engine_load_asset_bytes)
        (engine, "pcm", wav, sizeof(wav), "wav", &asset);
    assert(status == KOKORO_OK);
    KokoroEventDesc desc = {0};
    desc.name = "pcm";
    desc.clip_count = 1;
    desc.asset_ids = &asset;
    desc.volume = desc.pitch = 1.0f;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_OK);
    assert(kokoro_engine_play_event(engine, desc.name));
    float out[512];
    for (int block = 0; block < 2; ++block) {
        assert(kokoro_engine_render_interleaved(engine, out, 512) == 512);
        for (size_t i = 0; i < 512; ++i) assert(isfinite(out[i]));
        if (block == 0) assert(out[3] > 0.0f);
    }
    kokoro_engine_destroy(engine);
}

typedef struct {
    KokoroEngine* engine;
    uint32_t calls;
    uint64_t session;
} LogContext;

static void receive_logs(void* raw, const KokoroLogRecord* rows, uint32_t count) {
    LogContext* ctx = (LogContext*)raw;
    assert(ctx && count == 2 && rows[0].session_id == ctx->session);
    assert(rows[0].code == KOKORO_LOG_ASSET_LOAD_FAILED && !rows[0].summary);
    assert(rows[0].level == KOKORO_LOG_ERROR && rows[0].category == KOKORO_LOG_ASSET);
    assert(!strcmp(rows[0].resource, "broken.wav") && strlen(rows[0].message) > 0);
    assert(rows[1].code == rows[0].code && rows[1].summary && rows[1].count == 2);
    assert(kokoro_engine_process_logs(ctx->engine, 1) == KOKORO_ERR_BUSY);
    assert(kokoro_engine_set_log_callback(ctx->engine, NULL, NULL) == KOKORO_ERR_BUSY);
    KokoroDiagnostics stats;
    assert(kokoro_engine_diagnostics(ctx->engine, &stats) == 0 && stats.merged_logs == 2);
    ++ctx->calls;
}

static void check_logging(void) {
    KokoroEngineConfig config = kokoro_engine_config_default();
    assert(config.log_level == KOKORO_LOG_WARN && config.log_categories == KOKORO_LOG_ALL);
    config.log_level = KOKORO_LOG_INFO;
    KokoroEngine* engine = kokoro_engine_create(&config);
    KokoroLogRecord logs[2];
    assert(engine && kokoro_engine_read_logs(engine, NULL, 1) == KOKORO_ERR_NULL);
    assert(kokoro_engine_read_logs(engine, NULL, 0) == 0);
    assert(kokoro_engine_process_logs(engine, 1) == 0);
    assert(kokoro_engine_read_logs(engine, logs, 2) == 1);
    assert(logs[0].code == KOKORO_LOG_ENGINE_STARTED && logs[0].count == 1);
    LogContext ctx = {engine, 0, logs[0].session_id};
    assert(ctx.session && kokoro_engine_set_log_callback(engine, receive_logs, &ctx) == 0);
    assert(kokoro_engine_set_log_filter(engine, 6, KOKORO_LOG_ALL) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_log_filter(engine, 1, 256) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_log_filter(engine, KOKORO_LOG_WARN, KOKORO_LOG_ASSET) == 0);
    const uint8_t invalid[] = {1, 2, 3};
    uint64_t id = 0;
    for (int i=0; i<3; ++i)
        assert(kokoro_engine_load_asset_bytes(engine, "broken.wav", invalid, sizeof(invalid), "wav", &id) < 0);
    float pcm[128];
    assert(kokoro_engine_render_interleaved(engine, pcm, 64) == 64 && ctx.calls == 0);
    assert(kokoro_engine_flush_logs(engine) == 0 && ctx.calls == 0);
    assert(kokoro_engine_process_logs(engine, 8) == 2 && ctx.calls == 1);
    assert(kokoro_engine_set_log_callback(engine, NULL, NULL) == 0);
    assert(kokoro_engine_load_asset_bytes(engine, "again", invalid, sizeof(invalid), "wav", &id) < 0);
    assert(kokoro_engine_process_logs(engine, 8) == 0 && ctx.calls == 1);
    assert(kokoro_engine_read_logs(engine, logs, 2) == 1 && !strcmp(logs[0].resource, "again"));
    kokoro_engine_destroy(engine);
}

static void check_selectors(void) {
    KokoroEngineConfig config = kokoro_engine_config_default();
    KokoroEngine* engine = kokoro_engine_create(&config);
    uint64_t asset = 0, event = 0, voice = 0;
    assert(engine && kokoro_engine_load_asset_file(engine, "testdata/tone_440_1s.wav", &asset) == KOKORO_OK);
    KokoroSelectorRequirement conditions[] = {
        {0, KOKORO_SELECTOR_INHERITED, "Surface", "Wood"},
        {0, KOKORO_SELECTOR_GLOBAL_ONLY, "Gameplay", "Combat"}
    };
    KokoroParameterMapping gain = {.parameter="Speed", .input_max=1, .output_max=1};
    KokoroEventDesc desc = {0};
    desc.name = "C.Step";
    desc.asset_ids = &asset;
    desc.clip_count = 1;
    desc.pitch = desc.volume = 1;
    desc.parameter_mappings = &gain;
    desc.parameter_mapping_count = 1;
    desc.selector_requirement_count = 2;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_ERR_NULL);
    desc.selector_requirements = conditions;
    conditions[1].clip_index = 1;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_ERR_INVALID);
    conditions[1].clip_index = 0;
    conditions[1].scope = 2;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_ERR_INVALID);
    conditions[1].scope = KOKORO_SELECTOR_GLOBAL_ONLY;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_OK);
    uint64_t actor = kokoro_engine_create_audio_object(engine);
    assert(kokoro_engine_set_object_selector(engine, actor, "Surface", "Stone") == KOKORO_OK);
    assert(kokoro_engine_set_selector(engine, "Gameplay", "Combat") == KOKORO_OK);
    KokoroSelectorValue overrides[] = {{"Surface","Wood"}, {"Gameplay","Idle"}};
    KokoroParameterValue initial = {"Speed", 0.0f};
    KokoroEventParameters inputs = {2, NULL, 1, &initial};
    assert(!kokoro_engine_post_event(engine, desc.name, actor, 0, &inputs, &voice));
    assert(kokoro_last_handle_error() == KOKORO_ERR_NULL && voice == 0);
    inputs.selectors = overrides;
    initial.value = NAN;
    assert(!kokoro_engine_post_event(engine, desc.name, actor, 0, &inputs, &voice));
    assert(kokoro_last_handle_error() == KOKORO_ERR_INVALID && voice == 0);
    initial.value = 0.0f;
    uint64_t capture = 0, profiler = 0, stalled = 0;
    assert(kokoro_engine_subscribe_trace(engine, 16, &capture) == 0 && capture);
    assert(kokoro_engine_subscribe_trace(engine, 16, &profiler) == 0 && capture != profiler);
    assert(kokoro_engine_subscribe_trace(engine, 1, &stalled) == 0);
    assert(kokoro_engine_subscribe_trace(engine, 0, &stalled) == KOKORO_ERR_INVALID);
    uint64_t scheduled = kokoro_engine_schedule_instance(engine, desc.name, actor, 0, 8, 1, 0, &inputs, &voice);
    assert(scheduled && voice);
    uint64_t other_actor = kokoro_engine_create_audio_object(engine);
    assert(other_actor && other_actor != actor);
    uint64_t denied = kokoro_engine_schedule_instance(engine, desc.name, other_actor, 0, 8, 1, 0, NULL, NULL);
    assert(kokoro_engine_clear_selector(engine, "Gameplay") == KOKORO_OK);
    overrides[1].value = "Combat";
    uint64_t missing = kokoro_engine_post_event(engine, desc.name, actor, 0, &inputs, NULL);
    float pcm[1024];
    assert(kokoro_engine_render_interleaved(engine, pcm, 512) == 512);
    KokoroVoiceEvent game, exported[16], analyzed[16];
    assert(kokoro_engine_dispatch_traces(engine, 1) == 1);
    assert(kokoro_engine_dispatch_traces(engine, 64) == 3);
    assert(kokoro_engine_read_trace(engine, capture, NULL, 16) == KOKORO_ERR_NULL);
    assert(kokoro_engine_read_trace(engine, capture, exported, 16) == 4);
    assert(kokoro_engine_read_trace(engine, profiler, analyzed, 16) == 4);
    for (int i = 0; i < 4; ++i) {
        assert(kokoro_engine_poll_voice_event(engine, &game) == 1);
        assert(game.session_id && game.session_id == exported[i].session_id);
        assert(game.sequence == exported[i].sequence && game.sequence == analyzed[i].sequence);
        assert(game.instance_id == exported[i].instance_id && game.kind == analyzed[i].kind);
        assert(game.sample_position == exported[i].sample_position && game.reason == analyzed[i].reason);
        if (game.instance_id == denied) {
            assert(game.object_id == other_actor && game.reason == 1);
            assert(game.has_requested_sample && game.requested_sample == 8);
        } else if (game.instance_id == scheduled) {
            assert(game.object_id == actor && game.requested_sample == 8);
        }
    }
    KokoroTraceStats stats;
    assert(kokoro_engine_trace_stats(engine, stalled, &stats) == 0 && stats.dropped == 3);
    assert(kokoro_engine_trace_stats(engine, 0, &stats) == 0 && !stats.dropped);
    assert(kokoro_engine_unsubscribe_trace(engine, stalled) == 0);
    assert(kokoro_engine_read_trace(engine, stalled, exported, 16) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_unsubscribe_trace(engine, capture) == 0);
    assert(kokoro_engine_unsubscribe_trace(engine, profiler) == 0);
    uint32_t state, reason;
    assert(kokoro_engine_instance_status(engine, scheduled, &state, &reason) == KOKORO_OK);
    assert(state == KOKORO_INSTANCE_PLAYING);
    assert(kokoro_engine_instance_status(engine, denied, &state, &reason) == KOKORO_OK);
    assert(state == KOKORO_INSTANCE_REJECTED && reason == 1);
    assert(kokoro_engine_instance_status(engine, missing, &state, &reason) == KOKORO_OK);
    assert(state == KOKORO_INSTANCE_REJECTED && reason == 1);
    for (size_t i = 0; i < 1024; ++i) assert(pcm[i] == 0);
    assert(kokoro_engine_clear_instance_parameter(engine, scheduled, "Speed") == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(engine, pcm, 512) == 512);
    float peak, rms;
    assert(kokoro_engine_bus_meter(engine, 0, &peak, &rms) == KOKORO_OK && rms > 0);
    kokoro_engine_destroy(engine);
}

static void check_music(void) {
    KokoroEngine *e = kokoro_engine_create(NULL);
    uint64_t actor = kokoro_engine_create_audio_object(e), asset, event;
    assert(actor && kokoro_engine_load_asset_file(e, "testdata/tone_440_1s.wav", &asset) == 0);
    KokoroEventDesc d = {0};
    d.name = "stem";
    d.clip_count = 1;
    d.asset_ids = &asset;
    d.volume = d.pitch = 1;
    assert(kokoro_engine_register_event(e, &d, &event) == 0);
    KokoroMusicTrack tracks[] = {{"stem",1,NULL,0,0},{"stem",1,"mix",0,1}};
    KokoroTempoPoint points[] = {{0,28800,4},{2,14400,4}};
    KokoroMusicCue cue = {tracks,2,KOKORO_MUSIC_SEGMENT,12,KOKORO_GRID_BEAT,1,4};
    KokoroMusicGroup a = {0}, b;
    KokoroMusicChild children[2];
    assert(kokoro_engine_post_music(e,actor,0,NULL,2,&cue,&a,children) == KOKORO_ERR_NULL);
    assert(kokoro_engine_post_music(e,actor,0,points,2,&cue,NULL,NULL) == KOKORO_ERR_NULL);
    cue.grid = 3;
    assert(kokoro_engine_post_music(e,actor,0,points,2,&cue,&a,NULL) == KOKORO_ERR_INVALID && !a.parent);
    cue.grid = KOKORO_GRID_BEAT;
    assert(kokoro_engine_post_music(e,actor,0,points,2,&cue,&a,children) == 0);
    assert(a.parent && a.sync_group && a.target_sample == 100);
    assert(kokoro_engine_set_instance_parameter(e,a.parent,"mix",0.5f) == 0);
    cue.grid = KOKORO_GRID_BAR;
    cue.at = 101;
    cue.role = KOKORO_MUSIC_STINGER;
    cue.crossfade_frames = 0;
    assert(kokoro_engine_schedule_music(e,a.parent,&cue,&b,NULL) == 0);
    assert(a.parent == b.parent && a.sync_group != b.sync_group && b.target_sample == 600);
    float pcm[2048];
    assert(kokoro_engine_render_interleaved(e,pcm,128) == 128);
    assert(kokoro_engine_stop_instance(e,a.parent) == 0);
    assert(kokoro_engine_schedule_music(e,a.parent,&cue,&b,NULL) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_render_interleaved(e,pcm,1024) == 1024);
    KokoroVoiceEvent row;
    int started = 0, cancelled = 0;
    while (kokoro_engine_poll_voice_event(e,&row) == 1) {
        assert(row.parent_id == a.parent);
        if (row.kind == 0) {
            assert(started < 2 && row.sync_group == a.sync_group && row.target_sample == 100 && row.sample_position == 100);
            assert(children[started].instance == row.instance_id && children[started].voice == row.handle);
            ++started;
        }
        if (row.kind == 8) {
            assert(row.sync_group == b.sync_group && row.reason == KOKORO_REASON_STOPPED);
            ++cancelled;
        }
    }
    assert(started == 2 && cancelled == 2);
    kokoro_engine_destroy(e);
}

int main(void) {
    check_music();
    check_logging();
    check_selectors();
    check_nonfinite_pcm(false);
    check_nonfinite_pcm(true);
    const float programme[] = {1.0f, 1.0f};
    KokoroProgrammeMeter levels;
    assert(kokoro_analyze_programme(programme,2,48000,1,&levels)==KOKORO_OK);
    assert(levels.windows==0 && levels.true_peak_dbtp>2.0f);
    assert(kokoro_analyze_programme(programme,1,48000,2,&levels)==KOKORO_ERR_INVALID);
    assert(levels.windows==0 && levels.true_peak_dbtp>2.0f);
    KokoroPortal door = {{0,1},{0,0,0},{1,2,0},1};
    KokoroPortalPath path;
    float ear[3] = {4,0,2}, src[3] = {0,0,-2};
    assert(kokoro_portal_path(&door,1,0,ear,1,src,&path)==KOKORO_OK);
    assert(path.hops==1 && path.bands[0]>path.bands[2]);
    KokoroMaterialRay rays[2] = {{2,{{0.85f,0.35f,0.1f},{0.18f,0.04f,0.01f}}},{0,{{0}}}};
    KokoroAcousticSolution solution;
    assert(kokoro_solve_propagation(NULL,0,NULL,0,rays,2,0,ear,1,src,&solution)==KOKORO_OK);
    assert(solution.hits==1 && solution.blocked==0.5f);
    assert(fabsf(solution.transmission[1]-0.014f)<0.00001f && fabsf(solution.gain[1]-0.507f)<0.00001f);
    KokoroSlidingPanel panel = {0,{0,0,0},{0.96f,0.80f,0.55f}};
    float straight[3]={0,0,2};
    assert(kokoro_solve_propagation(&door,1,&panel,1,rays,1,0,straight,1,src,&solution)==KOKORO_OK);
    assert(fabsf(solution.gain[1]-0.8f)<0.00001f);
    panel.offset[0]=1;
    assert(kokoro_solve_propagation(&door,1,&panel,1,rays,1,0,straight,1,src,&solution)==KOKORO_OK);
    assert(fabsf(solution.gain[1]*solution.gain[1]-0.82f)<0.00001f);
    rays[0].count=5;
    assert(kokoro_solve_propagation(&door,1,&panel,1,rays,1,0,straight,1,src,&solution)==KOKORO_ERR_INVALID);
    assert(kokoro_solve_propagation(NULL,0,NULL,0,NULL,1,0,ear,1,src,&solution)==KOKORO_ERR_NULL);
    assert(kokoro_solve_propagation(NULL,0,NULL,0,rays,33,0,ear,1,src,&solution)==KOKORO_ERR_INVALID);
    assert(fabsf(solution.gain[1]*solution.gain[1]-0.82f)<0.00001f);
    KokoroRoomBake bake = {{6,3,4},{2,1,2},{1,1,2},{0.5f,0,0,0,0,0},1,48000};
    float ir_room[1024];
    int n_room = kokoro_bake_room(&bake,NULL,0);
    assert(n_room>0 && kokoro_bake_room(&bake,ir_room,1024)==n_room);
    KokoroEngineConfig config = kokoro_engine_config_default();
    assert(config.channels == 2 && config.sample_rate == 48000);
    KokoroEngine* engine = kokoro_engine_create_with_effect_limits(&config, 1, 2);
    assert(engine != NULL);
    uint64_t asset = 0, event = 0;
    assert(kokoro_engine_load_asset_file(engine, NULL, &asset) == KOKORO_ERR_NULL);
    assert(kokoro_engine_load_asset_file(engine, "\xff", &asset) == KOKORO_ERR_UTF8);
    assert(kokoro_engine_load_asset_file(engine, "testdata/tone_440_1s.wav", &asset) == KOKORO_OK);
    KokoroEventDesc desc;
    memset(&desc, 0, sizeof(desc));
    desc.name = "C.Header";
    desc.clip_count = 1;
    desc.asset_ids = &asset;
    desc.volume = desc.pitch = 1.0f;
    desc.max_instances = 1;
    assert(kokoro_engine_register_event(engine, &desc, &event) == KOKORO_OK);
    KokoroParameterChange change = {"speed", 0.2f, false};
    assert(kokoro_engine_set_parameters(engine, 0, event, &change, 1) == KOKORO_ERR_INVALID);
    KokoroParameterMapping speed = {.parameter="Speed", .input_max=1, .output_max=1, .curve=4, .exponent=2, .smoothing_ms=5};
    desc.parameter_mapping_count=1;
    desc.parameter_mappings=&speed;
    uint64_t replacement = 0;
    assert(kokoro_engine_replace_event(engine, &desc, &replacement) == KOKORO_OK);
    assert(replacement == event);
    change.name="Speed";
    assert(kokoro_engine_set_parameters(engine, 0, event, &change, 1) == KOKORO_OK);
    assert(kokoro_engine_unload_asset(engine, asset) == KOKORO_OK);
    uint64_t voice = kokoro_engine_play_event(engine, desc.name);
    assert(voice != 0 && kokoro_last_handle_error() == KOKORO_OK);
    float pcm[512];
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    KokoroStats stats;
    memset(&stats, 0, sizeof(stats));
    assert(kokoro_engine_stats(engine, &stats) == KOKORO_OK);
    assert(stats.total_plays == 1 && stats.sample_position == 256);
    KokoroVoiceEvent trace;
    assert(kokoro_engine_poll_voice_event(engine, NULL) == KOKORO_ERR_NULL);
    assert(kokoro_engine_poll_voice_event(engine, &trace) == 1);
    assert(trace.handle == voice && trace.kind == 0 && trace.reason == 0);
    assert(trace.instance_id == 0 && trace.object_id == 0 && trace.event_id == event);
    assert(trace.asset_id == asset && trace.asset_revision == 1 && trace.bus_id == 0);
    assert(trace.has_requested_sample == 0 && trace.sample_position == 0);
    assert(trace.transition == KOKORO_TRANSITION_NONE);
    assert(kokoro_engine_stop_with_fade(engine, voice, 0.0f) == KOKORO_OK);
    assert(kokoro_engine_add_gain_effect(engine, 0, 1.0f) == KOKORO_OK);
    assert(kokoro_engine_add_gain_effect(engine, 0, 1.0f) == KOKORO_ERR_CAPACITY);
    uint32_t emitter = 0;
    assert(kokoro_engine_create_emitter(engine, &emitter) == KOKORO_OK);
    assert(kokoro_engine_destroy_emitter(engine, emitter) == KOKORO_OK);
    uint64_t object = kokoro_engine_create_audio_object(engine);
    assert(object && kokoro_engine_set_object_selector(engine, object, "Floor", "Stone") == KOKORO_OK);
    assert(kokoro_engine_set_object_parameter(engine, object, "Speed", 0.5f) == KOKORO_OK);
    uint64_t instance = kokoro_engine_post_event(engine, desc.name, object, 0, NULL, &voice);
    assert(instance && voice);
    uint32_t instance_state = 0, instance_reason = 0;
    assert(kokoro_engine_instance_status(engine, instance, &instance_state, &instance_reason) == KOKORO_OK);
    assert(instance_state == KOKORO_INSTANCE_SUBMITTED && instance_reason == 0);
    assert(kokoro_engine_instance_status(engine, 999999, &instance_state, NULL) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_user_volume(engine, 0, 0.5f) == KOKORO_OK);
    uint64_t mix = kokoro_engine_push_mix_layer(engine, 0, -6.0f, 0.0f);
    assert(mix && kokoro_engine_set_mix_layer_weight(engine, mix, 0.5f, 0.0f) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    assert(kokoro_engine_instance_status(engine, instance, &instance_state, &instance_reason) == KOKORO_OK);
    assert(instance_state == KOKORO_INSTANCE_PLAYING && instance_reason == 0);
    assert(kokoro_engine_instance_status(engine, instance, NULL, &instance_reason) == KOKORO_ERR_NULL);
    uint64_t second_voice = 0;
    uint64_t second = kokoro_engine_post_event(engine, desc.name, object, 0, NULL, &second_voice);
    assert(second && second_voice);
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    uint32_t second_state = 0, second_reason = 0;
    assert(kokoro_engine_instance_status(engine, second, &second_state, &second_reason) == KOKORO_OK);
    assert(second_state == KOKORO_INSTANCE_REJECTED && second_reason == 3);
    float peak, rms;
    assert(kokoro_engine_bus_meter(engine, 0, &peak, &rms) == KOKORO_OK && peak >= rms && rms > 0.0f);
    assert(kokoro_engine_set_playback_diagnostics(NULL, true) == KOKORO_ERR_NULL);
    assert(kokoro_engine_set_playback_diagnostics(engine, true) == KOKORO_OK);
    while (kokoro_engine_poll_voice_event(engine, &trace) == 1) {}
    assert(kokoro_engine_set_bus_mute(engine, 0, true) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    assert(kokoro_engine_poll_voice_event(engine, &trace) == 1);
    assert(trace.kind == KOKORO_VOICE_ROUTE_MUTED && trace.instance_id == instance);
    assert(trace.object_id == object && trace.handle == voice && trace.sample_position == 768);
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    assert(kokoro_engine_poll_voice_event(engine, &trace) == 0);
    assert(kokoro_engine_set_bus_mute(engine, 0, false) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(engine, pcm, 256) == 256);
    assert(kokoro_engine_poll_voice_event(engine, &trace) == 1);
    assert(trace.kind == KOKORO_VOICE_ROUTE_RESTORED && trace.sample_position == 1280);
    KokoroBlockStats block;
    assert(kokoro_engine_block_stats(engine, &block) == KOKORO_OK);
    assert(block.block_number > 0 && block.stats.active_voices >= block.scheduled_voices);
    assert(kokoro_engine_clear_object_selector(engine, object, "Floor") == KOKORO_OK);
    assert(kokoro_engine_clear_object_parameter(engine, object, "Speed") == KOKORO_OK);
    assert(kokoro_engine_clear_instance_parameter(engine, instance, "Speed") == KOKORO_OK);
    assert(kokoro_engine_pop_mix_layer(engine, mix, 5.0f) == KOKORO_OK);
    assert(kokoro_engine_stop_instance(engine, instance) == KOKORO_OK);
    assert(kokoro_engine_destroy_audio_object(engine, object) == KOKORO_OK);
    float lufs, tp;
    assert(kokoro_engine_master_levels(engine, &lufs, &tp) == KOKORO_OK);
    assert(kokoro_engine_save_snapshot(engine, "bed") == KOKORO_OK);
    uint64_t bed = kokoro_engine_push_snapshot(engine, "bed", 2, 0.5f, 15.f);
    assert(bed && kokoro_engine_pop_mix_layer(engine, bed, 10.f) == KOKORO_OK);
    kokoro_engine_destroy(engine);

    KokoroEngineConfig managed_config = config;
    managed_config.max_voices = 2;
    KokoroVoiceGroupBudget managed_group;
    memset(&managed_group, 0, sizeof(managed_group));
    managed_group.id = 1;
    managed_group.max_real_voices = 2;
    managed_group.reserved_real_voices = 1;
    KokoroVoiceManagementConfig management = kokoro_voice_management_config_default(4);
    management.group_count = 1;
    management.groups = &managed_group;
    KokoroEngine* managed = kokoro_engine_create_with_voice_management(&managed_config, &management);
    assert(managed != NULL);
    assert(kokoro_engine_voice_management_enabled(managed));
    KokoroVoiceManagementStats vm_stats;
    memset(&vm_stats, 0, sizeof(vm_stats));
    assert(kokoro_engine_voice_management_stats(managed, &vm_stats) == KOKORO_OK);
    assert(vm_stats.version == KOKORO_VOICE_MANAGEMENT_VERSION);
    assert(vm_stats.size == (uint32_t)sizeof(vm_stats));
    KokoroEventVoicePolicy policy = kokoro_event_voice_policy_default();
    assert(policy.version == KOKORO_EVENT_VOICE_POLICY_VERSION);
    assert(policy.size == (uint32_t)sizeof(policy));
    uint64_t managed_asset = 0, managed_event = 0;
    assert(kokoro_engine_load_asset_file(managed, "testdata/tone_440_1s.wav", &managed_asset) == KOKORO_OK);
    KokoroEventDesc managed_desc;
    memset(&managed_desc, 0, sizeof(managed_desc));
    managed_desc.name = "C.Managed";
    managed_desc.clip_count = 1;
    managed_desc.asset_ids = &managed_asset;
    managed_desc.volume = managed_desc.pitch = 1.0f;
    managed_desc.loop_mode = 1;
    assert(kokoro_engine_register_event_with_voice_group_and_policy(
               managed, &managed_desc, 1, true, &policy, &managed_event) == KOKORO_OK);
    uint64_t actor = kokoro_engine_create_audio_object(managed);
    uint64_t scheduled_voice = 0;
    uint64_t scheduled_instance = kokoro_engine_schedule_instance(
        managed, managed_desc.name, actor, 0, 37, 1, 0, NULL, &scheduled_voice);
    assert(scheduled_instance && scheduled_voice && actor);
    assert(kokoro_engine_render_interleaved(managed, pcm, 256) == 256);
    assert(kokoro_engine_poll_voice_event(managed, &trace) == 1);
    assert(trace.kind == 7 && trace.sample_position == 0);
    assert(trace.has_requested_sample == 1 && trace.requested_sample == 37);
    assert(trace.instance_id == scheduled_instance && trace.object_id == actor);
    assert(trace.handle == scheduled_voice && trace.event_id == managed_event);
    assert(trace.asset_id == managed_asset && trace.asset_revision == 1 && trace.bus_id == 0);
    assert(kokoro_engine_poll_voice_event(managed, &trace) == 1);
    assert(trace.kind == 0 && trace.sample_position == 37);
    assert(kokoro_engine_virtualize_voice(managed, scheduled_voice) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(managed, pcm, 64) == 64);
    assert(kokoro_engine_poll_voice_event(managed, &trace) == 1);
    assert(trace.kind == 9 && trace.transition == KOKORO_TRANSITION_HOST_CONTROL);
    assert(kokoro_engine_poll_voice_event(managed, &trace) == 0);
    assert(trace.handle == scheduled_voice && trace.kind == 9);
    assert(kokoro_engine_stop_instance(managed, scheduled_instance) == KOKORO_OK);
    uint64_t managed_voice = kokoro_engine_play_event(managed, managed_desc.name);
    assert(managed_voice != 0);
    assert(kokoro_engine_render_interleaved(managed, pcm, 256) == 256);
    assert(kokoro_engine_virtualize_voice(managed, managed_voice) == KOKORO_OK);
    assert(kokoro_engine_realize_voice(managed, managed_voice) == KOKORO_OK);
    assert(kokoro_engine_set_voice_virtual(managed, managed_voice, false) == KOKORO_OK);
    uint32_t dry = 0, wet = 0;
    assert(kokoro_engine_create_bus(managed, "dry", 0, &dry) == KOKORO_OK);
    assert(kokoro_engine_create_bus(managed, "wet", 0, &wet) == KOKORO_OK);
    KokoroEqBand eq[] = {{KOKORO_EQ_LOW_SHELF, 150, .707f, 4},
                         {KOKORO_EQ_PEAK, 1200, 2, -6}, {KOKORO_EQ_HIGH_SHELF, 8000, .707f, 3}};
    assert(kokoro_engine_add_eq_effect(managed, wet, NULL, 1) == KOKORO_ERR_NULL);
    assert(kokoro_engine_add_eq_effect(managed, wet, eq, 9) == KOKORO_ERR_INVALID);
    eq[2].kind = 3;
    assert(kokoro_engine_add_eq_effect(managed, wet, eq, 3) == KOKORO_ERR_INVALID);
    eq[2].kind = KOKORO_EQ_HIGH_SHELF;
    assert(kokoro_engine_add_eq_effect(managed, wet, eq, 3) == KOKORO_OK);
    assert(kokoro_engine_set_bus_effect_param_at(managed, wet, 0, "b2.gain_db", 6) == KOKORO_OK);
    assert(kokoro_engine_set_bus_effect_param_at(managed, wet, 0, "b2.q", 0) == KOKORO_ERR_INVALID);
    KokoroSidechain key = {dry, 1, 10, 1, 6, -24, 5, 20, 80};
    assert(kokoro_engine_set_sidechain(managed, wet, &key) == KOKORO_OK);
    assert(kokoro_engine_set_sidechain(managed, dry, &key) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_sidechain(managed, wet, NULL) == KOKORO_OK);
    KokoroBusSend edge = {dry, wet, 0.25f};
    assert(kokoro_engine_replace_bus_sends(managed, &edge, 1) == KOKORO_OK);
    assert(kokoro_engine_add_lowpass_effect(managed, dry, 1000.f, 0.7f) == KOKORO_OK);
    KokoroBusParameterTarget cutoff = {KOKORO_BUS_FILTER_FREQUENCY, dry, 0};
    KokoroBusParameterTarget send = {KOKORO_BUS_SEND_GAIN, dry, wet};
    assert(kokoro_engine_bind_bus_parameter(managed, "depth", cutoff, 0, 1, 16000, 800, 1) == KOKORO_OK);
    assert(kokoro_engine_bind_bus_parameter(managed, "depth", send, 0, 1, 0, 1, 0) == KOKORO_OK);
    KokoroBusParameterMapping automation[2] = {0};
    automation[0].parameter = "depth";
    automation[0].target.kind = KOKORO_BUS_VOLUME;
    automation[0].target.bus = dry;
    automation[0].curve = KOKORO_PARAMETER_DECIBELS;
    automation[0].mode = KOKORO_PARAMETER_MULTIPLY;
    automation[0].input_max = 1.0f;
    automation[0].output_min = -6.0f;
    automation[0].smoothing_ms = 5.0f;
    automation[1] = automation[0];
    automation[1].target = send;
    automation[1].curve = KOKORO_PARAMETER_STEPPED;
    automation[1].mode = KOKORO_PARAMETER_OVERRIDE;
    automation[1].output_min = 0.0f;
    automation[1].output_max = 1.0f;
    assert(kokoro_engine_bind_bus_parameters(managed, automation, 2) == KOKORO_ERR_INVALID);
    automation[1].steps = 4;
    assert(kokoro_engine_bind_bus_parameters(managed, automation, 2) == KOKORO_OK);
    assert(kokoro_engine_set_parameter(managed, "depth", 1) == KOKORO_OK);
    assert(kokoro_engine_set_bus_effect_bypass(managed, dry, 0, true, 5) == KOKORO_OK);
    assert(kokoro_engine_set_bus_latency_compensation(managed, wet, 256) == KOKORO_OK);
    assert(kokoro_engine_set_bus_latency_compensation(managed, wet, 65537) == KOKORO_ERR_CAPACITY);
    assert(kokoro_engine_set_resampling_quality(managed, KOKORO_RESAMPLE_HIGH) == KOKORO_OK);
    assert(kokoro_engine_set_resampling_quality(managed, 3) == KOKORO_ERR_INVALID);
    KokoroBinauralStats ears = {0};
    assert(kokoro_engine_binaural_stats(managed, &ears) == KOKORO_OK);
    assert(ears.voice_limit == 0 && ears.target_percent == 0);
    assert(kokoro_engine_enable_builtin_hrtf_adaptive(managed, 32768, 1, 1, 300) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_binaural(managed, true, KOKORO_DEFAULT_BINAURAL_TAP_BUDGET) == KOKORO_OK);
    KokoroSpatialListener views[4] = {0};
    views[0].forward[2] = -1; views[0].up[1] = 1; views[0].weight = 1;
    views[1] = views[0]; views[1].position[0] = 1;
    assert(kokoro_engine_set_listeners(managed, views, 2) == KOKORO_OK);
    assert(kokoro_engine_set_listeners(managed, NULL, 1) == KOKORO_ERR_NULL);
    assert(kokoro_engine_set_listeners(managed, NULL, 5) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_create_emitter(managed, &emitter) == KOKORO_OK);
    assert(kokoro_engine_set_emitter_motion(managed, emitter, 0, 0, -2, 0, 0, 1) == KOKORO_OK);
    KokoroDirectivity cone = {{0,0,1}, 25, 70, .2f};
    assert(kokoro_engine_set_emitter_directivity(managed, emitter, &cone) == KOKORO_OK);
    cone.inner_degrees = 70;
    assert(kokoro_engine_set_emitter_directivity(managed, emitter, &cone) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_emitter_air_absorption(managed, emitter, 0, .1f, .2f) == KOKORO_OK);
    assert(kokoro_engine_set_emitter_air_absorption(managed, emitter, 0, -1, 0) == KOKORO_ERR_INVALID);
    KokoroPropagation wall = {0, 48000, 0.8f, {0.7f, 0.4f, 0.1f}};
    assert(kokoro_engine_set_emitter_propagation(managed, emitter, 0, wall) == KOKORO_OK);
    wall.valid_frames = 0;
    assert(kokoro_engine_set_emitter_propagation(managed, emitter, 0, wall) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_emitter_occlusion(managed, emitter, 0, 0, 0.5f) == KOKORO_OK);
    assert(kokoro_engine_set_emitter_occlusion_filtered(managed, emitter, 1, 0, 0.25f, 1200.f) == KOKORO_OK);
    KokoroReverbZone room = {{0,0,0}, 2, 4, 0.5f};
    assert(kokoro_engine_set_reverb_zones(managed, wet, &room, 1) == KOKORO_OK);
    KokoroAttenuationPoint knot = {0.5f, 0.25f};
    KokoroSpatialEvent spatial = {1, 10, 1, 1, &knot, 1, 1, &policy};
    managed_desc.name = "Spatial";
    managed_desc.bus_id = dry;
    managed_desc.spatial_profile = KOKORO_SPATIAL_HRTF_MEDIUM;
    assert(kokoro_engine_register_spatial_event(managed, &managed_desc, &spatial, false, &managed_event) == KOKORO_OK);
    assert(kokoro_engine_post_event(managed, "Spatial", actor, emitter, NULL, NULL) != 0);
    assert(kokoro_engine_render_interleaved(managed, pcm, 256) == 256);
    assert(kokoro_engine_bus_meter(managed, wet, &peak, &rms) == KOKORO_OK && rms > 0);
    assert(kokoro_engine_set_emitter_directivity(managed, emitter, NULL) == KOKORO_OK);
    assert(kokoro_engine_set_emitter_air_absorption(managed, emitter, 0, 0, 0) == KOKORO_OK);
    uint64_t positioned = kokoro_engine_play_event_at_with_profile(
        managed, "Spatial", 0, 0, -1, KOKORO_SPATIAL_PAN);
    assert(positioned != 0);
    KokoroMotionSample motion;
    assert(kokoro_engine_set_motion_config(managed, 343.f, 0.5f, 2) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_motion_config(managed, 343.f, 0.5f, 1) == KOKORO_OK);
    assert(kokoro_engine_motion_sample(managed, &motion) == 0);
    assert(kokoro_engine_probe_motion(managed, positioned) == KOKORO_OK);
    assert(kokoro_engine_set_voice_spatial_profile(managed, positioned, KOKORO_SPATIAL_AUTO) == KOKORO_OK);
    assert(kokoro_engine_set_voice_spatial_profile(managed, positioned, KOKORO_SPATIAL_INHERIT) == KOKORO_OK);
    float left[] = {1.f,0.f}, right[] = {0.f,1.f};
    KokoroHrirDirection point = {{0,0,-1}, 2, left, right};
    assert(kokoro_engine_set_hrir(managed, 48000, &point, 1, 1) == KOKORO_ERR_CAPACITY);
    assert(kokoro_engine_set_hrir(managed, 44100, &point, 1, 100) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_hrir(managed, 48000, &point, 1, 100) == KOKORO_OK);
    assert(kokoro_engine_set_hrtf_bank(managed, NULL, 1, 100) == KOKORO_ERR_NULL);
    const uint8_t truncated[] = {'K', 'H', 'R', 'F'};
    assert(kokoro_engine_set_hrtf_bank(managed, truncated, sizeof(truncated), 100) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_hrtf_bank_ex(managed, truncated, sizeof(truncated), 100,
        KOKORO_HRTF_BILINEAR) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_render_interleaved(managed, pcm, 256) == 256);
    assert(kokoro_engine_motion_sample(managed, &motion) == 1);
    assert(motion.voice == positioned && motion.selected == KOKORO_SPATIAL_HRTF_MEDIUM);
    /* Exercise the grouped FIR, scalar remainder and four-view pose changes
       with the public ABI, including builds without an embedded bank. */
    const float axes[4][2] = {{0,-1},{1,0},{0,1},{-1,0}};
    float impulses[4][128] = {{0}};
    KokoroHrirDirection points[4];
    for (int i = 0; i < 4; ++i) {
        views[i] = views[0];
        views[i].forward[0] = axes[i][0];
        views[i].forward[2] = axes[i][1];
        views[i].position[0] = axes[i][0] * 0.25f;
        views[i].position[2] = axes[i][1] * 0.25f;
        impulses[i][3 + i * 5] = 0.8f;
        impulses[i][127] = 0.01f;
        points[i] = (KokoroHrirDirection){{axes[i][0], 0, axes[i][1]}, 128,
                                          impulses[i], impulses[(4-i)%4]};
    }
    assert(kokoro_engine_set_listeners(managed, views, 4) == KOKORO_OK);
    assert(kokoro_engine_set_hrir(managed, 48000, points, 4, 256) == KOKORO_OK);
    for (int i = 0; i < 12; ++i) {
        assert(kokoro_engine_set_voice_position(managed, positioned, axes[i%4][0], 0.2f,
                                                axes[i%4][1]) == KOKORO_OK);
        assert(kokoro_engine_render_interleaved(managed, pcm, 253) == 253);
        assert(kokoro_engine_motion_sample(managed, &motion) == 1);
        assert(motion.selected == KOKORO_SPATIAL_HRTF_MEDIUM);
        for (int j = 0; j < 2 * 253; ++j) assert(isfinite(pcm[j]));
    }
    assert(kokoro_engine_probe_motion(managed, 0) == KOKORO_OK);
    assert(kokoro_engine_set_binaural(managed, false, 0) == KOKORO_OK);
    assert(kokoro_engine_set_bus_latency_compensation(managed, wet, 0) == KOKORO_OK);
    assert(kokoro_engine_set_resampling_quality(managed, KOKORO_RESAMPLE_BALANCED) == KOKORO_OK);
    assert(kokoro_engine_clear_parameter(managed, "depth") == KOKORO_OK);
    assert(kokoro_engine_unbind_bus_parameter(managed, "depth", send) == KOKORO_OK);
    assert(kokoro_engine_replace_bus_sends(managed, NULL, 0) == KOKORO_OK);
    assert(kokoro_engine_set_reverb_zones(managed, wet, NULL, 0) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(managed, pcm, 256) == 256);
    assert(kokoro_engine_add_lookahead_limiter(managed, 0, 0.9f, 96) == KOKORO_OK);
    KokoroEnvironmentZone hall = {wet,{0,0,0},{3,2,4},1,0.4f,2};
    assert(kokoro_engine_set_environments(managed, &hall, 1) == KOKORO_OK);
    assert(kokoro_engine_add_room_reverb(managed, wet, 8, 1.5f, 0.4f, 0.5f, 0.6f) == KOKORO_OK);
    assert(kokoro_engine_set_environments(managed, NULL, 0) == KOKORO_OK);
    kokoro_engine_destroy(managed);

    KokoroEngine* ir_engine = kokoro_engine_create(NULL);
    assert(ir_engine != NULL);
    float ir[] = {0.5f, 0.25f, 0.1f, -0.1f};
    uint32_t ir_slot = UINT32_MAX;
    assert(kokoro_engine_set_bus_latency_compensation(ir_engine, 0, KOKORO_CONVOLUTION_LATENCY) == KOKORO_OK);
    assert(kokoro_engine_add_convolution_reverb(ir_engine, 0, ir, 3, 2, 48000, &ir_slot) == KOKORO_ERR_INVALID);
    assert(ir_slot == UINT32_MAX);
    assert(kokoro_engine_add_convolution_reverb(ir_engine, 0, ir, 4, 2, 48000, &ir_slot) == KOKORO_OK);
    assert(ir_slot == 0);
    assert(kokoro_engine_set_bus_effect_bypass(ir_engine, 0, ir_slot, true, 5.0f) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(ir_engine, pcm, 256) == 256);
    kokoro_engine_destroy(ir_engine);

    KokoroEngine* tp_engine = kokoro_engine_create(NULL);
    uint32_t tp_slot = UINT32_MAX;
    assert(tp_engine != NULL);
    assert(kokoro_engine_add_true_peak_limiter(tp_engine, 0, 0.04f, 240, NULL) == KOKORO_ERR_NULL);
    assert(kokoro_engine_add_true_peak_limiter(tp_engine, 0, 1.1f, 240, &tp_slot) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_add_true_peak_limiter(tp_engine, 0, 0.04f, KOKORO_MIN_TRUE_PEAK_FRAMES-1, &tp_slot) == KOKORO_ERR_INVALID);
    assert(kokoro_engine_set_bus_latency_compensation(tp_engine, 0, 239) == KOKORO_OK);
    assert(kokoro_engine_add_true_peak_limiter(tp_engine, 0, 0.04f, 240, &tp_slot) == KOKORO_ERR_CAPACITY);
    assert(tp_slot == UINT32_MAX);
    assert(kokoro_engine_set_bus_latency_compensation(tp_engine, 0, 240) == KOKORO_OK);
    assert(kokoro_engine_add_true_peak_limiter(tp_engine, 0, 0.04f, 240, &tp_slot) == KOKORO_OK);
    assert(tp_slot == 0);
    assert(kokoro_engine_load_asset_file(tp_engine, "testdata/tone_440_1s.wav", &asset) == KOKORO_OK);
    memset(&desc, 0, sizeof(desc));
    desc.name = "C.TruePeak";
    desc.clip_count = 1;
    desc.asset_ids = &asset;
    desc.volume = desc.pitch = 1.0f;
    assert(kokoro_engine_register_event(tp_engine, &desc, &event) == KOKORO_OK);
    assert(kokoro_engine_play_event(tp_engine, desc.name) != 0);
    assert(kokoro_engine_render_interleaved(tp_engine, pcm, 256) == 256);
    for (size_t i = 0; i < 480; ++i) assert(pcm[i] == 0.f);
    assert(kokoro_engine_render_interleaved(tp_engine, pcm, 256) == 256);
    assert(kokoro_engine_master_levels(tp_engine, &lufs, &tp) == KOKORO_OK);
    /* The fixture fades in over the first 10 ms. Check both attack and sustain. */
    assert(tp > 0.f && tp <= 0.040001f);
    for (int i = 0; i < 3; ++i) {
        assert(kokoro_engine_render_interleaved(tp_engine, pcm, 256) == 256);
        assert(kokoro_engine_master_levels(tp_engine, &lufs, &tp) == KOKORO_OK);
        assert(tp > 0.f && tp <= 0.040001f);
    }
    assert(tp > 0.039f);
    assert(kokoro_engine_set_bus_effect_bypass(tp_engine, 0, tp_slot, true, 0.f) == KOKORO_OK);
    assert(kokoro_engine_render_interleaved(tp_engine, pcm, 256) == 256);
    assert(kokoro_engine_master_levels(tp_engine, &lufs, &tp) == KOKORO_OK && tp > 0.04f);
    kokoro_engine_destroy(tp_engine);

    managed_group.reserved_real_voices = 3;
    assert(kokoro_engine_create_with_voice_management(&managed_config, &management) == NULL);
    return 0;
}
