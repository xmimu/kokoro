use std::ffi::CString;
use std::ptr;

use kokoro_ffi::*;

#[test]
fn ffi_end_to_end_offline() {
    let cfg = kokoro_engine_config_default();
    assert_eq!(cfg.channels, 2);
    let engine = unsafe { kokoro_engine_create(&cfg) };
    assert!(!engine.is_null());

    // Generate a small 1-second mono WAV in memory.
    let mut wav = Vec::new();
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut cursor = std::io::Cursor::new(&mut wav);
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for i in 0..4_800 {
            let sample = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
            writer
                .write_sample((sample * 0.5 * i16::MAX as f32) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }
    let key = CString::new("tone").unwrap();
    let ext = CString::new("wav").unwrap();
    let mut asset_id = 0u64;
    let rc = unsafe {
        kokoro_engine_load_asset_bytes(
            engine,
            key.as_ptr(),
            wav.as_ptr(),
            wav.len(),
            ext.as_ptr(),
            &mut asset_id,
        )
    };
    assert_eq!(rc, KOKORO_OK);
    assert!(asset_id > 0);

    let name = CString::new("SFX.Test").unwrap();
    let asset_ids = [asset_id];
    let desc = KokoroEventDesc {
        name: name.as_ptr(),
        bus_id: 0,
        clip_count: 1,
        asset_ids: asset_ids.as_ptr(),
        clip_volumes: ptr::null(),
        clip_pitches: ptr::null(),
        clip_weights: ptr::null(),
        volume: 1.0,
        pitch: 1.0,
        selection_mode: 0,
        loop_mode: 0,
        priority: 128,
        max_instances: 0,
        concurrency_mode: 0,
        spatial_enabled: 0,
        fade_in_ms: 0.0,
        fade_out_ms: 5.0,
        volume_randomization: 0.0,
        pitch_randomization: 0.0,
        cooldown_ms: 0.0,
        clip_loop_starts: ptr::null(),
        clip_loop_ends: ptr::null(),
        rtpc_binding_count: 0,
        rtpc_bindings: ptr::null(),
        clip_switch_groups: ptr::null(),
        clip_switch_values: ptr::null(),
        clip_state_groups: ptr::null(),
        clip_state_values: ptr::null(),
    };
    let mut event_id = 0u64;
    let rc = unsafe { kokoro_engine_register_event(engine, &desc, &mut event_id) };
    assert_eq!(rc, KOKORO_OK);
    assert!(event_id > 0);

    let handle = unsafe { kokoro_engine_play_event(engine, name.as_ptr()) };
    assert!(handle > 0);

    let frames = 4_800usize;
    let mut out = vec![0.0_f32; frames * 2];
    let rc = unsafe { kokoro_engine_render_interleaved(engine, out.as_mut_ptr(), frames as u32) };
    assert_eq!(rc, frames as i32);
    assert!(out.iter().cloned().fold(0.0_f32, |a, b| a.max(b.abs())) > 0.4);

    let mut stats = KokoroStats::default();
    let rc = unsafe { kokoro_engine_stats(engine, &mut stats) };
    assert_eq!(rc, KOKORO_OK);
    assert_eq!(stats.total_plays, 1);
    assert_eq!(stats.completed_voices, 1);
    assert_eq!(stats.sample_position, frames as u64);

    // Silence after finish.
    let rc = unsafe { kokoro_engine_render_interleaved(engine, out.as_mut_ptr(), 256) };
    assert_eq!(rc, 256);
    assert!(out[..512].iter().all(|s| s.abs() < 1e-6));

    // Auxiliary calls.
    let mut emitter = 0u32;
    assert_eq!(
        unsafe { kokoro_engine_create_emitter(engine, &mut emitter) },
        KOKORO_OK
    );
    assert!(emitter > 0);
    assert_eq!(
        unsafe { kokoro_engine_set_listener(engine, 0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0) },
        KOKORO_OK
    );
    let mut bus_id = 0u32;
    let bus_name = CString::new("SFX").unwrap();
    assert_eq!(
        unsafe { kokoro_engine_create_bus(engine, bus_name.as_ptr(), 0, &mut bus_id) },
        KOKORO_OK
    );
    assert!(bus_id > 0);
    assert_eq!(
        unsafe { kokoro_engine_set_bus_volume(engine, bus_id, 0.5) },
        KOKORO_OK
    );
    unsafe { kokoro_engine_destroy(engine) };
}

#[test]
fn ffi_extended_features() {
    let cfg = kokoro_engine_config_default();
    let engine = unsafe { kokoro_engine_create(&cfg) };
    assert!(!engine.is_null());

    let reverb_name = CString::new("Reverb").unwrap();
    let sfx_name = CString::new("SFX").unwrap();
    let mut reverb_bus = 0u32;
    let mut sfx_bus = 0u32;
    assert_eq!(
        unsafe { kokoro_engine_create_bus(engine, reverb_name.as_ptr(), 0, &mut reverb_bus) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_create_bus(engine, sfx_name.as_ptr(), 0, &mut sfx_bus) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_set_bus_send(engine, sfx_bus, reverb_bus, 0.25) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_add_gain_effect(engine, 0, 1.0) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_add_compressor_effect(engine, 0, -12.0, 4.0, 5.0, 100.0) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_add_reverb_effect(engine, reverb_bus, 0.5, 0.5, 0.2, 1.0, 1.0) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_add_chorus_effect(engine, sfx_bus, 0.5, 2.0, 12.0, 0.2) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_add_delay_effect(engine, sfx_bus, 120.0, 0.2, 0.1) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_add_limiter_effect(engine, 0, 0.95) },
        KOKORO_OK
    );

    let effect = CString::new("gain").unwrap();
    let param = CString::new("gain").unwrap();
    assert_eq!(
        unsafe {
            kokoro_engine_set_bus_effect_param(engine, 0, effect.as_ptr(), param.as_ptr(), 0.5)
        },
        KOKORO_OK
    );

    let rtpc = CString::new("Speed").unwrap();
    let group = CString::new("Surface").unwrap();
    let switch_value = CString::new("Metal").unwrap();
    let state_group = CString::new("Mode").unwrap();
    let state_value = CString::new("Idle").unwrap();
    assert_eq!(
        unsafe { kokoro_engine_set_rtpc(engine, rtpc.as_ptr(), 0.5) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_set_switch(engine, group.as_ptr(), switch_value.as_ptr()) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_set_state(engine, state_group.as_ptr(), state_value.as_ptr()) },
        KOKORO_OK
    );

    let snapshot = CString::new("TestSnapshot").unwrap();
    assert_eq!(
        unsafe { kokoro_engine_save_snapshot(engine, snapshot.as_ptr()) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_apply_snapshot(engine, snapshot.as_ptr()) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_remove_snapshot(engine, snapshot.as_ptr()) },
        KOKORO_OK
    );

    // Build a small WAV and exercise decoded/streaming/async loading + scheduling.
    let mut wav = Vec::new();
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut cursor = std::io::Cursor::new(&mut wav);
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for i in 0..4_800 {
            let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
            writer
                .write_sample((s * 0.5 * i16::MAX as f32) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }
    let key = CString::new("tone").unwrap();
    let ext = CString::new("wav").unwrap();
    let mut asset_id = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes(
                engine,
                key.as_ptr(),
                wav.as_ptr(),
                wav.len(),
                ext.as_ptr(),
                &mut asset_id,
            )
        },
        KOKORO_OK
    );

    let name = CString::new("SFX.Scheduled").unwrap();
    let ids = [asset_id];
    let desc = KokoroEventDesc {
        name: name.as_ptr(),
        bus_id: sfx_bus,
        clip_count: 1,
        asset_ids: ids.as_ptr(),
        clip_volumes: ptr::null(),
        clip_pitches: ptr::null(),
        clip_weights: ptr::null(),
        volume: 1.0,
        pitch: 1.0,
        selection_mode: 0,
        loop_mode: 0,
        priority: 128,
        max_instances: 0,
        concurrency_mode: 0,
        spatial_enabled: 0,
        fade_in_ms: 0.0,
        fade_out_ms: 5.0,
        volume_randomization: 0.0,
        pitch_randomization: 0.0,
        cooldown_ms: 0.0,
        clip_loop_starts: ptr::null(),
        clip_loop_ends: ptr::null(),
        rtpc_binding_count: 0,
        rtpc_bindings: ptr::null(),
        clip_switch_groups: ptr::null(),
        clip_switch_values: ptr::null(),
        clip_state_groups: ptr::null(),
        clip_state_values: ptr::null(),
    };
    let mut event_id = 0u64;
    assert_eq!(
        unsafe { kokoro_engine_register_event(engine, &desc, &mut event_id) },
        KOKORO_OK
    );
    let handle = unsafe { kokoro_engine_schedule_event(engine, name.as_ptr(), 100) };
    assert!(handle > 0);
    assert_eq!(
        unsafe { kokoro_engine_add_voice_gain_effect(engine, handle, 0.5) },
        KOKORO_OK
    );
    let mut pcm = vec![0.0_f32; 256 * 2];
    assert_eq!(
        unsafe { kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 256) },
        256
    );
    assert!(pcm.iter().any(|s| s.abs() > 0.01));

    let stream_key = CString::new("stream.wav").unwrap();
    let mut stream_asset = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes_streaming(
                engine,
                stream_key.as_ptr(),
                wav.as_ptr(),
                wav.len(),
                ext.as_ptr(),
                &mut stream_asset,
            )
        },
        KOKORO_OK
    );
    assert!(stream_asset > 0);

    let async_key = CString::new("async.wav").unwrap();
    let async_handle = unsafe {
        kokoro_engine_load_asset_bytes_async(
            engine,
            async_key.as_ptr(),
            wav.as_ptr(),
            wav.len(),
            ext.as_ptr(),
        )
    };
    assert!(async_handle > 0);
    let mut async_asset = 0u64;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let rc = unsafe { kokoro_engine_poll_asset_load(engine, async_handle, &mut async_asset) };
        if rc == KOKORO_OK {
            break;
        }
        assert_eq!(rc, KOKORO_LOAD_PENDING);
        assert!(std::time::Instant::now() < deadline, "async load timed out");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(async_asset > 0);

    unsafe { kokoro_engine_set_memory_budget(engine, 1) };
    let mut rejected_asset = 0u64;
    let budget_key = CString::new("tone_budget").unwrap();
    let rc = unsafe {
        kokoro_engine_load_asset_bytes(
            engine,
            budget_key.as_ptr(),
            wav.as_ptr(),
            wav.len(),
            ext.as_ptr(),
            &mut rejected_asset,
        )
    };
    assert!(rc < 0);
    unsafe { kokoro_engine_set_memory_budget(engine, -1) };
    assert!(unsafe { kokoro_engine_memory_usage_bytes(engine) } > 0);

    unsafe { kokoro_engine_destroy(engine) };
}

#[test]
fn control_calls_can_overlap_the_audio_callback() {
    let engine = unsafe { kokoro_engine_create(ptr::null()) };
    assert!(!engine.is_null());
    let address = engine as usize;
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let engine = address as *mut KokoroEngine;
            let mut pcm = [0.0; 256];
            for _ in 0..1000 {
                assert_eq!(
                    unsafe { kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 128) },
                    128
                );
            }
        });
        let address = engine as usize;
        scope.spawn(move || {
            let engine = address as *mut KokoroEngine;
            for _ in 0..1000 {
                let mut stats = KokoroStats::default();
                assert_eq!(
                    unsafe { kokoro_engine_stats(engine, &mut stats) },
                    KOKORO_OK
                );
                let result = unsafe { kokoro_engine_set_bus_volume(engine, 0, 0.5) };
                assert!(result == KOKORO_OK || result == KOKORO_ERR_QUEUE_FULL);
            }
        });
    });
    unsafe {
        kokoro_engine_destroy(engine);
    }
}

#[test]
fn submission_errors_distinguish_capacity_budget_and_backpressure() {
    let config = KokoroEngineConfig {
        max_commands: 1,
        max_buses: 1,
        ..Default::default()
    };
    let engine = unsafe { kokoro_engine_create(&config) };
    let name = c"test".as_ptr();
    let bytes = include_bytes!("../../../testdata/tone_440_1s.wav");
    unsafe {
        let mut bus = 0;
        assert_eq!(
            kokoro_engine_create_bus(engine, name, 0, &mut bus),
            KOKORO_ERR_CAPACITY
        );
        assert_eq!(kokoro_engine_stop_all(engine), KOKORO_OK);
        assert_eq!(kokoro_engine_stop_all(engine), KOKORO_ERR_QUEUE_FULL);
        kokoro_engine_set_memory_budget(engine, 1);
        assert_eq!(
            kokoro_engine_load_asset_bytes_async(
                engine,
                name,
                bytes.as_ptr(),
                bytes.len(),
                c"wav".as_ptr()
            ),
            0
        );
        assert_eq!(kokoro_last_handle_error(), KOKORO_ERR_BUDGET);
        std::thread::spawn(|| {
            assert_eq!(
                kokoro_engine_play_event(ptr::null_mut(), c"bad".as_ptr()),
                0
            );
            assert_eq!(kokoro_last_handle_error(), KOKORO_ERR_NULL);
        })
        .join()
        .unwrap();
        assert_eq!(kokoro_last_handle_error(), KOKORO_ERR_BUDGET);
        kokoro_engine_destroy(engine);
    }
}

#[test]
fn ffi_voice_management_config_diagnostics_and_control() {
    let mut wav = Vec::new();
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut cursor = std::io::Cursor::new(&mut wav);
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for _ in 0..64 {
            writer.write_sample(8_000i16).unwrap();
        }
        writer.finalize().unwrap();
    }
    let mut cfg = kokoro_engine_config_default();
    cfg.max_voices = 1;
    let mut vm = kokoro_voice_management_config_default(2);
    let groups = [KokoroVoiceGroupBudget {
        id: 5,
        max_real_voices: 1,
        radius: 10.0,
        max_within_radius: 1,
        reserved_real_voices: 0,
    }];
    vm.group_count = 1;
    vm.groups = groups.as_ptr();
    let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
    assert!(!engine.is_null());
    assert!(unsafe { kokoro_engine_voice_management_enabled(engine) });

    // Invalid version/size is rejected without creating an engine.
    let mut invalid = vm;
    invalid.version = 99;
    assert!(unsafe { kokoro_engine_create_with_voice_management(&cfg, &invalid) }.is_null());
    invalid = vm;
    invalid.size = 1;
    assert!(unsafe { kokoro_engine_create_with_voice_management(&cfg, &invalid) }.is_null());

    let key = CString::new("loop").unwrap();
    let ext = CString::new("wav").unwrap();
    let mut asset = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes(
                engine,
                key.as_ptr(),
                wav.as_ptr(),
                wav.len(),
                ext.as_ptr(),
                &mut asset,
            )
        },
        KOKORO_OK
    );
    let name = CString::new("VM.Loop").unwrap();
    let desc = KokoroEventDesc {
        name: name.as_ptr(),
        bus_id: 0,
        clip_count: 1,
        asset_ids: &asset,
        clip_volumes: ptr::null(),
        clip_pitches: ptr::null(),
        clip_weights: ptr::null(),
        volume: 1.0,
        pitch: 1.0,
        selection_mode: 0,
        loop_mode: 1,
        priority: 100,
        max_instances: 0,
        concurrency_mode: 0,
        spatial_enabled: 1,
        fade_in_ms: 0.0,
        fade_out_ms: 0.0,
        volume_randomization: 0.0,
        pitch_randomization: 0.0,
        cooldown_ms: 0.0,
        clip_loop_starts: ptr::null(),
        clip_loop_ends: ptr::null(),
        rtpc_binding_count: 0,
        rtpc_bindings: ptr::null(),
        clip_switch_groups: ptr::null(),
        clip_switch_values: ptr::null(),
        clip_state_groups: ptr::null(),
        clip_state_values: ptr::null(),
    };
    let mut event = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group(engine, &desc, 5, true, &mut event)
        },
        KOKORO_OK
    );
    assert!(event > 0);
    let mut policy = kokoro_event_voice_policy_default();
    assert_eq!(policy.version, KOKORO_EVENT_VOICE_POLICY_VERSION);
    policy.below_threshold = 2;
    policy.over_limit = 3;
    policy.on_realize = 1;
    policy.has_max_virtual_ms = 1;
    policy.max_virtual_ms = 50.0;
    let mut replaced = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_replace_event_with_voice_group_and_policy(
                engine,
                &desc,
                5,
                true,
                &policy,
                &mut replaced,
            )
        },
        KOKORO_OK
    );
    assert_eq!(replaced, event);
    let mut invalid_policy = policy;
    invalid_policy.over_limit = 0;
    assert_eq!(
        unsafe {
            kokoro_engine_replace_event_with_voice_group_and_policy(
                engine,
                &desc,
                5,
                true,
                &invalid_policy,
                &mut replaced,
            )
        },
        KOKORO_ERR_INVALID
    );
    let first = unsafe { kokoro_engine_play_event_at(engine, name.as_ptr(), 0.0, 0.0, 0.0) };
    let second = unsafe { kokoro_engine_play_event_at(engine, name.as_ptr(), 1.0, 0.0, 0.0) };
    assert!(first > 0 && second > 0);
    let mut pcm = vec![0.0f32; 64 * 2];
    assert_eq!(
        unsafe { kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 64) },
        64
    );
    let mut stats = KokoroVoiceManagementStats::default();
    assert_eq!(
        unsafe { kokoro_engine_voice_management_stats(engine, &mut stats) },
        KOKORO_OK
    );
    assert_eq!(stats.version, KOKORO_VOICE_MANAGEMENT_VERSION);
    assert_eq!((stats.real_voices, stats.virtual_voices), (1, 1));
    assert!(stats.virtualizations >= 1);
    assert!(stats.peak_real_voices >= 1);
    assert_eq!(
        unsafe { kokoro_engine_virtualize_voice(engine, first) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 64) },
        64
    );
    let _ = unsafe { kokoro_engine_realize_voice(engine, second) };
    assert_eq!(
        unsafe { kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 64) },
        64
    );
    assert_eq!(
        unsafe { kokoro_engine_set_voice_virtual(engine, first, false) },
        KOKORO_OK
    );
    assert_eq!(
        unsafe { kokoro_engine_set_voice_virtual(engine, 999_999, true) },
        KOKORO_OK
    );
    unsafe { kokoro_engine_destroy(engine) };
}
