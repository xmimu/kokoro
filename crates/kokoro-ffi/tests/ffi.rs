use std::ffi::CString;
use std::ptr;

use kokoro_ffi::*;

#[test]
fn scene_controls_validate_arrays_and_copy_hrir_before_render() {
    let cfg = KokoroEngineConfig {
        max_voices: 1,
        ..Default::default()
    };
    unsafe {
        let engine = kokoro_engine_create(&cfg);
        assert!(!engine.is_null());
        assert_eq!(
            kokoro_engine_set_listeners(engine, ptr::null(), 0),
            KOKORO_ERR_INVALID
        );
        assert_eq!(
            kokoro_engine_set_reverb_zones(engine, 1, ptr::null(), 9),
            KOKORO_ERR_INVALID
        );
        assert_eq!(
            kokoro_engine_replace_bus_sends(engine, ptr::null(), 1),
            KOKORO_ERR_NULL
        );
        assert_eq!(
            kokoro_engine_replace_bus_sends(engine, ptr::null(), u32::MAX),
            KOKORO_ERR_INVALID
        );
        let mut point = KokoroHrirDirection {
            direction: [0., 0., -1.],
            taps: 1,
            left: ptr::null(),
            right: ptr::null(),
        };
        // Keep this bank's budget below the optional parametric kernel length.
        let apply = |p: &KokoroHrirDirection| kokoro_engine_set_hrir(engine, 48000, p, 1, 2);
        assert_eq!(apply(&point), KOKORO_ERR_NULL);
        point.taps = 257;
        assert_eq!(apply(&point), KOKORO_ERR_INVALID);
        let mut left = [0.5f32, 0.];
        let mut right = [0., 0.25f32];
        point.taps = 2;
        point.left = left.as_ptr();
        point.right = right.as_ptr();
        assert_eq!(apply(&point), KOKORO_OK);
        left.fill(0.);
        right.fill(0.);
        point.left = left.as_ptr();
        point.right = right.as_ptr();
        assert_eq!(apply(&point), KOKORO_ERR_INVALID);
        let mut bytes = Vec::new();
        let mut w = hound::WavWriter::new(
            std::io::Cursor::new(&mut bytes),
            hound::WavSpec {
                channels: 1,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        w.write_sample(16384i16).unwrap();
        w.finalize().unwrap();
        let mut asset = 0;
        assert_eq!(
            kokoro_engine_load_asset_bytes(
                engine,
                c"tap".as_ptr(),
                bytes.as_ptr(),
                bytes.len(),
                c"wav".as_ptr(),
                &mut asset
            ),
            KOKORO_OK
        );
        // The ABI descriptor contains only scalars and nullable raw pointers.
        let mut desc: KokoroEventDesc = std::mem::zeroed();
        desc.name = c"tap".as_ptr();
        desc.volume = 1.;
        desc.pitch = 1.;
        desc.asset_ids = &asset;
        desc.clip_count = 1;
        let mut event = 0;
        let mut spatial = KokoroSpatialEvent {
            min_distance: 1.,
            max_distance: 10.,
            gain: 1.,
            point_count: 1,
            points: ptr::null(),
            has_voice_group: 0,
            voice_group: 0,
            policy: ptr::null(),
        };
        assert_eq!(
            kokoro_engine_register_spatial_event(engine, &desc, &spatial, false, &mut event),
            KOKORO_ERR_NULL
        );
        spatial.point_count = 0;
        assert_eq!(
            kokoro_engine_register_spatial_event(engine, &desc, &spatial, false, &mut event),
            KOKORO_OK
        );
        assert_ne!(
            kokoro_engine_play_event_at(engine, desc.name, 0., 0., -1.),
            0
        );
        let mut pcm = [0.; 8];
        assert_eq!(
            kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 4),
            4
        );
        assert_eq!(pcm, [0.25, 0., 0., 0.125, 0., 0., 0., 0.]);
        // The synthetic model cannot fit. Its explicit override must pan.
        assert_ne!(
            kokoro_engine_play_event_at_with_profile(engine, desc.name, 0., 0., -1., 2),
            0
        );
        let dry = render_frames(engine, 4);
        assert!(dry[0] > 0.3 && (dry[0] - dry[1]).abs() < 1e-6);
        let mut bank = include_bytes!("../../kokoro-hrtf/tests/impulses.khrtf").to_vec();
        let install = |bytes: &[u8], budget| {
            kokoro_engine_set_hrtf_bank(engine, bytes.as_ptr(), bytes.len(), budget)
        };
        assert_eq!(install(&bank, 4), KOKORO_ERR_CAPACITY);
        assert_eq!(install(&bank, 5), KOKORO_OK);
        // This asymmetric fixture is valid in nearest mode only.
        for mode in [1, 2, u32::MAX] {
            assert_eq!(
                kokoro_engine_set_hrtf_bank_ex(engine, bank.as_ptr(), bank.len(), 5, mode),
                KOKORO_ERR_INVALID
            );
        }
        bank.fill(0);
        assert_eq!(install(&bank, 5), KOKORO_ERR_INVALID);
        assert_eq!(
            kokoro_engine_set_hrtf_bank(engine, ptr::null(), usize::MAX, 5),
            KOKORO_ERR_INVALID
        );
        assert_ne!(
            kokoro_engine_play_event_at(engine, desc.name, 1., 0., 0.),
            0
        );
        assert_eq!(
            kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 4),
            4
        );
        assert_eq!(pcm, [0., 0.375, 0., -0.125, 0.125, 0., 0., 0.]);
        let cube = include_bytes!("../../kokoro-hrtf/tests/cube.khrtf");
        assert_eq!(
            kokoro_engine_set_hrtf_bank_ex(engine, cube.as_ptr(), cube.len(), 5, 2),
            KOKORO_OK
        );
        let ring = include_bytes!("../../kokoro-hrtf/tests/ring.khrtf");
        assert_eq!(
            kokoro_engine_set_hrtf_bank_ex(engine, ring.as_ptr(), ring.len(), 5, 1),
            KOKORO_OK
        );
        let (x, z) = std::f32::consts::FRAC_PI_8.sin_cos();
        assert_ne!(kokoro_engine_play_event_at(engine, desc.name, x, 0., -z), 0);
        assert_eq!(
            kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 4),
            4
        );
        for (sample, expected) in pcm.iter().zip([0.25, 0.5, 0.25, 0., 0., 0., 0., 0.]) {
            assert!((sample - expected).abs() < 1e-5);
        }
        kokoro_engine_destroy(engine);
    }
}

#[test]
fn required_strings_distinguish_null_from_invalid_utf8() {
    let engine = unsafe { kokoro_engine_create(ptr::null()) };
    let mut id = 0;
    let mut bus = 0;
    let invalid = [255u8, 0];
    for (value, code) in [
        (ptr::null(), KOKORO_ERR_NULL),
        (invalid.as_ptr().cast(), KOKORO_ERR_UTF8),
    ] {
        assert_eq!(
            unsafe { kokoro_engine_load_asset_file(engine, value, &mut id) },
            code
        );
        assert_eq!(
            unsafe { kokoro_engine_create_bus(engine, value, 0, &mut bus) },
            code
        );
        assert_eq!(unsafe { kokoro_engine_play_event(engine, value) }, 0);
        assert_eq!(kokoro_last_handle_error(), code);
    }
    let bytes = include_bytes!("../../../testdata/tone_440_1s.wav");
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes(
                engine,
                c"tone".as_ptr(),
                bytes.as_ptr(),
                bytes.len(),
                ptr::null(),
                &mut id,
            )
        },
        KOKORO_OK
    );
    unsafe { kokoro_engine_destroy(engine) };
}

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
        spatial_profile: 0,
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
fn ffi_rejects_invalid_byte_lengths_and_event_codes() {
    let cfg = kokoro_engine_config_default();
    let engine = unsafe { kokoro_engine_create(&cfg) };
    assert!(!engine.is_null());

    let key = CString::new("invalid-input").unwrap();
    let data = std::ptr::NonNull::<u8>::dangling().as_ptr();
    let invalid_len = isize::MAX as usize + 1;
    let mut asset_id = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes(
                engine,
                key.as_ptr(),
                data,
                invalid_len,
                ptr::null(),
                &mut asset_id,
            )
        },
        KOKORO_ERR_INVALID
    );
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes_streaming(
                engine,
                key.as_ptr(),
                data,
                invalid_len,
                ptr::null(),
                &mut asset_id,
            )
        },
        KOKORO_ERR_INVALID
    );
    assert_eq!(
        unsafe {
            kokoro_engine_reload_asset_bytes(
                engine,
                key.as_ptr(),
                data,
                invalid_len,
                ptr::null(),
                false,
            )
        },
        0
    );
    assert_eq!(kokoro_last_handle_error(), KOKORO_ERR_INVALID);
    assert_eq!(
        unsafe {
            kokoro_engine_load_asset_bytes_async(
                engine,
                key.as_ptr(),
                data,
                invalid_len,
                ptr::null(),
            )
        },
        0
    );
    assert_eq!(kokoro_last_handle_error(), KOKORO_ERR_INVALID);

    let wav = include_bytes!("../../../testdata/tone_440_1s.wav");
    let ext = CString::new("wav").unwrap();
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

    let name = CString::new("invalid-event").unwrap();
    let asset_ids = [asset_id];
    let mut desc = KokoroEventDesc {
        name: name.as_ptr(),
        bus_id: KOKORO_MASTER_BUS,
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
        spatial_profile: 0,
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

    desc.selection_mode = 99;
    assert_eq!(
        unsafe { kokoro_engine_register_event(engine, &desc, &mut event_id) },
        KOKORO_ERR_INVALID
    );
    desc.selection_mode = 0;
    desc.loop_mode = 99;
    assert_eq!(
        unsafe { kokoro_engine_register_event(engine, &desc, &mut event_id) },
        KOKORO_ERR_INVALID
    );
    desc.loop_mode = 0;
    desc.concurrency_mode = 99;
    assert_eq!(
        unsafe { kokoro_engine_register_event(engine, &desc, &mut event_id) },
        KOKORO_ERR_INVALID
    );
    desc.concurrency_mode = 0;
    let parameter = CString::new("invalid-target").unwrap();
    let binding = KokoroRtpcBinding {
        parameter: parameter.as_ptr(),
        target: 99,
        input_min: 0.0,
        input_max: 1.0,
        output_min: 0.0,
        output_max: 1.0,
        ..Default::default()
    };
    desc.rtpc_binding_count = 1;
    desc.rtpc_bindings = &binding;
    assert_eq!(
        unsafe { kokoro_engine_register_event(engine, &desc, &mut event_id) },
        KOKORO_ERR_INVALID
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
        spatial_profile: 0,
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
        spatial_profile: 0,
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
    assert_eq!(
        policy.size,
        std::mem::size_of::<KokoroEventVoicePolicy>() as u32
    );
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
    assert_eq!(
        unsafe {
            kokoro_engine_replace_event_with_voice_group_and_policy(
                engine,
                &desc,
                5,
                true,
                ptr::null(),
                &mut replaced,
            )
        },
        KOKORO_ERR_NULL
    );
    let mut bad_version = policy;
    bad_version.version = 99;
    assert_eq!(
        unsafe {
            kokoro_engine_replace_event_with_voice_group_and_policy(
                engine,
                &desc,
                5,
                true,
                &bad_version,
                &mut replaced,
            )
        },
        KOKORO_ERR_INVALID
    );
    let mut bad_size = policy;
    bad_size.size = 1;
    assert_eq!(
        unsafe {
            kokoro_engine_replace_event_with_voice_group_and_policy(
                engine,
                &desc,
                5,
                true,
                &bad_size,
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
    assert_eq!(
        stats.size,
        std::mem::size_of::<KokoroVoiceManagementStats>() as u32
    );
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

fn pcm_wav(samples: &[f32]) -> Vec<u8> {
    let mut wav = Vec::new();
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(&mut wav);
    let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
    for &sample in samples {
        writer
            .write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
            .unwrap();
    }
    writer.finalize().unwrap();
    wav
}

fn load_pcm_wav(engine: *mut KokoroEngine, key: &str, samples: &[f32]) -> u64 {
    let wav = pcm_wav(samples);
    let key = CString::new(key).unwrap();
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
    assert!(asset > 0);
    asset
}

fn event_desc<'a>(
    name: &'a CString,
    asset_ids: &'a [u64],
    loop_mode: u32,
    volume: f32,
    priority: u32,
) -> KokoroEventDesc {
    KokoroEventDesc {
        name: name.as_ptr(),
        bus_id: 0,
        clip_count: asset_ids.len() as u32,
        asset_ids: asset_ids.as_ptr(),
        clip_volumes: ptr::null(),
        clip_pitches: ptr::null(),
        clip_weights: ptr::null(),
        volume,
        pitch: 1.0,
        selection_mode: 0,
        loop_mode,
        priority,
        max_instances: 0,
        concurrency_mode: 0,
        spatial_enabled: 0,
        spatial_profile: 0,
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
    }
}

fn render_frames(engine: *mut KokoroEngine, frames: usize) -> Vec<f32> {
    let mut pcm = vec![0.0_f32; frames * 2];
    assert_eq!(
        unsafe { kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), frames as u32) },
        frames as i32
    );
    pcm
}

#[test]
fn spatial_profile_inherits_overrides_and_restores_the_event() {
    unsafe {
        let engine = kokoro_engine_create(&KokoroEngineConfig {
            max_voices: 1,
            ..Default::default()
        });
        assert!(!engine.is_null());
        let point = KokoroHrirDirection {
            direction: [0., 0., -1.],
            taps: 1,
            left: &0.,
            right: &1.,
        };
        assert_eq!(
            kokoro_engine_set_hrir(engine, 48000, &point, 1, 256),
            KOKORO_OK
        );
        // Parametric overrides were admitted, so a replacement must budget
        // for an existing synthetic kernel as well as the one-tap measurement.
        assert_eq!(
            kokoro_engine_set_hrir(engine, 48000, &point, 1, 1),
            KOKORO_ERR_CAPACITY
        );
        let name = CString::new("profile").unwrap();
        let assets = [load_pcm_wav(engine, "mono", &[0.25; 512])];
        let mut desc = event_desc(&name, &assets, 1, 1., 100);
        let mut id = 0;
        desc.spatial_enabled = 1;
        for invalid in [-1, 6, 256, i32::MAX] {
            desc.spatial_profile = invalid;
            assert_eq!(
                kokoro_engine_register_event(engine, &desc, &mut id),
                KOKORO_ERR_INVALID
            );
        }
        desc.spatial_profile = 1; // Pan by default, even with a bank installed.
        assert_eq!(
            kokoro_engine_register_event(engine, &desc, &mut id),
            KOKORO_OK
        );
        let voice = kokoro_engine_play_event_at(engine, desc.name, 0., 0., -1.);
        assert_ne!(voice, 0);
        let pan = render_frames(engine, 1);
        assert!(pan[0] > 0.1 && (pan[0] - pan[1]).abs() < 1e-6);
        let change = |p| kokoro_engine_set_voice_spatial_profile(engine, voice, p);
        let play = |p| kokoro_engine_play_event_at_with_profile(engine, desc.name, 0., 0., -1., p);
        assert_eq!(
            kokoro_engine_set_voice_spatial_profile(engine, 0, 1),
            KOKORO_ERR_INVALID
        );
        assert_eq!(
            kokoro_engine_set_voice_spatial_profile(ptr::null_mut(), voice, 0),
            KOKORO_ERR_NULL
        );
        for invalid in [-2, 6, 256, i32::MAX] {
            assert_eq!(change(invalid), KOKORO_ERR_INVALID);
            assert_eq!(play(invalid), 0);
            assert_eq!(kokoro_last_handle_error(), KOKORO_ERR_INVALID);
        }
        for profile in [0, 3, 4, 5] {
            assert_eq!(change(profile), KOKORO_OK);
            render_frames(engine, 256);
            let right_only = render_frames(engine, 1);
            assert!(right_only[0].abs() < 1e-6 && right_only[1] > 0.2);
        }
        assert_eq!(change(2), KOKORO_OK);
        render_frames(engine, 256);
        assert!(render_frames(engine, 1)[0] > 0.1);
        assert_eq!(change(-1), KOKORO_OK);
        render_frames(engine, 256);
        assert_eq!(render_frames(engine, 1), pan);
        assert_eq!(kokoro_engine_stop_with_fade(engine, voice, 0.), KOKORO_OK);
        render_frames(engine, 256);
        // Explicit Auto overrides Pan from the first sample.
        assert_ne!(play(0), 0);
        let start = render_frames(engine, 1);
        assert!(start[0].abs() < 1e-6 && start[1] > 0.2);
        kokoro_engine_destroy(engine);
    }
}

#[test]
fn bus_rtpc_batch_validates_before_submission_and_drives_master_volume() {
    unsafe {
        let engine = kokoro_engine_create(ptr::null());
        assert!(!engine.is_null());
        let name = CString::new("constant").unwrap();
        let assets = [load_pcm_wav(engine, "mono", &[0.25; 512])];
        let desc = event_desc(&name, &assets, 1, 1., 100);
        let mut id = 0;
        assert_eq!(
            kokoro_engine_register_event(engine, &desc, &mut id),
            KOKORO_OK
        );
        assert_ne!(kokoro_engine_play_event(engine, desc.name), 0);
        let unity = render_frames(engine, 1)[0];
        assert!(unity > 0.);
        let gain = || render_frames(engine, 1)[0] / unity;
        let bind = |batch: &[KokoroBusRtpcBinding]| {
            kokoro_engine_bind_bus_rtpcs(engine, batch.as_ptr(), batch.len() as u32)
        };
        let level = KokoroBusRtpcBinding {
            parameter: c"level".as_ptr(),
            target: KokoroBusRtpcTarget {
                kind: 3,
                bus: 0,
                index_or_target: 0,
            },
            input_max: 1.,
            output_max: 1.,
            ..Default::default()
        };
        assert_eq!(
            kokoro_engine_bind_bus_rtpcs(ptr::null_mut(), &level, 1),
            KOKORO_ERR_NULL
        );
        assert_eq!(
            kokoro_engine_bind_bus_rtpcs(engine, ptr::null(), 0),
            KOKORO_OK
        );
        assert_eq!(
            kokoro_engine_bind_bus_rtpcs(engine, ptr::null(), 1),
            KOKORO_ERR_NULL
        );
        assert_eq!(
            kokoro_engine_bind_bus_rtpcs(engine, &level, u32::MAX),
            KOKORO_ERR_INVALID
        );
        assert_eq!(
            kokoro_engine_set_rtpc(engine, level.parameter, 0.25),
            KOKORO_OK
        );
        for (parameter, error) in [
            (ptr::null(), KOKORO_ERR_NULL),
            (c"\xff".as_ptr(), KOKORO_ERR_UTF8),
        ] {
            assert_eq!(
                bind(&[level, KokoroBusRtpcBinding { parameter, ..level }]),
                error
            );
        }
        for bad in [
            KokoroBusRtpcBinding { curve: 6, ..level },
            KokoroBusRtpcBinding { mode: 3, ..level },
            KokoroBusRtpcBinding {
                smoothing_ms: f32::NAN,
                ..level
            },
            KokoroBusRtpcBinding {
                curve: 3,
                steps: 65537,
                ..level
            },
            KokoroBusRtpcBinding {
                curve: 4,
                exponent: -1.,
                ..level
            },
            KokoroBusRtpcBinding {
                curve: 5,
                end_slope: 3.1,
                ..level
            },
            KokoroBusRtpcBinding {
                target: KokoroBusRtpcTarget {
                    index_or_target: 1,
                    ..level.target
                },
                ..level
            },
        ] {
            assert_eq!(bind(&[level, bad]), KOKORO_ERR_INVALID);
        }
        assert_eq!(gain(), 1.);
        assert_eq!(
            kokoro_engine_unbind_bus_rtpc(engine, level.parameter, level.target),
            KOKORO_ERR_INVALID
        );
        for (curve, lo, hi, expected) in [
            (0, 0., 1., 0.25),
            (1, -20., 0., 10f32.powf(-15. / 20.)),
            (2, 0.0625, 1., 0.125),
            (3, 0., 1., 0.),
            (4, 0., 1., 0.0625),
            (5, 0., 1., 0.15625),
        ] {
            let item = KokoroBusRtpcBinding {
                curve,
                output_min: lo,
                output_max: hi,
                steps: 2,
                exponent: 2.,
                ..level
            };
            assert_eq!(bind(&[item]), KOKORO_OK);
            assert!((gain() - expected).abs() < 1e-5, "curve {curve}");
        }
        let add = KokoroBusRtpcBinding {
            parameter: c"add".as_ptr(),
            mode: 1,
            ..level
        };
        let scale = KokoroBusRtpcBinding {
            parameter: c"scale".as_ptr(),
            mode: 2,
            ..level
        };
        assert_eq!(
            kokoro_engine_set_rtpc(engine, add.parameter, 0.5),
            KOKORO_OK
        );
        assert_eq!(
            kokoro_engine_set_rtpc(engine, scale.parameter, 0.5),
            KOKORO_OK
        );
        assert_eq!(bind(&[level, add, scale]), KOKORO_OK);
        assert!((gain() - 0.375).abs() < 1e-5);
        assert_eq!(kokoro_engine_clear_rtpc(engine, add.parameter), KOKORO_OK);
        assert!((gain() - 0.125).abs() < 1e-5);
        let ramp = KokoroBusRtpcBinding {
            priority: 1,
            smoothing_ms: 1.,
            output_max: 2.,
            ..scale
        };
        assert_eq!(bind(&[scale, ramp]), KOKORO_OK);
        let fade = render_frames(engine, 48);
        assert!((fade[2 * 24 - 2] / unity - 0.1875).abs() < 1e-5);
        assert!((fade[2 * 48 - 2] / unity - 0.25).abs() < 1e-5);
        kokoro_engine_destroy(engine);
    }
}

fn vm_stats(engine: *mut KokoroEngine) -> KokoroVoiceManagementStats {
    let mut stats = KokoroVoiceManagementStats::default();
    assert_eq!(
        unsafe { kokoro_engine_voice_management_stats(engine, &mut stats) },
        KOKORO_OK
    );
    stats
}

fn poll_events(engine: *mut KokoroEngine) -> Vec<(u64, u32, u32)> {
    let mut events = Vec::new();
    loop {
        let mut event = KokoroVoiceEvent::default();
        let rc = unsafe { kokoro_engine_poll_voice_event(engine, &mut event) };
        assert!(rc >= 0);
        if rc == 0 {
            return events;
        }
        events.push((event.handle, event.kind, event.reason));
    }
}

#[test]
fn ffi_voice_group_reserved_real_voices_are_enforced() {
    let mut cfg = kokoro_engine_config_default();
    cfg.max_voices = 1;
    let mut vm = kokoro_voice_management_config_default(2);
    let over_group = [KokoroVoiceGroupBudget {
        id: 1,
        max_real_voices: 1,
        radius: 0.0,
        max_within_radius: 0,
        reserved_real_voices: 2,
    }];
    vm.group_count = 1;
    vm.groups = over_group.as_ptr();
    assert!(unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) }.is_null());

    let over_sum = [
        KokoroVoiceGroupBudget {
            id: 1,
            max_real_voices: 1,
            radius: 0.0,
            max_within_radius: 0,
            reserved_real_voices: 1,
        },
        KokoroVoiceGroupBudget {
            id: 2,
            max_real_voices: 1,
            radius: 0.0,
            max_within_radius: 0,
            reserved_real_voices: 1,
        },
    ];
    vm.group_count = 2;
    vm.groups = over_sum.as_ptr();
    assert!(unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) }.is_null());

    let samples = vec![0.25_f32; 2_000];
    cfg.max_voices = 2;
    let mut vm = kokoro_voice_management_config_default(3);
    let groups = [
        KokoroVoiceGroupBudget {
            id: 1,
            max_real_voices: 2,
            radius: 0.0,
            max_within_radius: 0,
            reserved_real_voices: 1,
        },
        KokoroVoiceGroupBudget {
            id: 2,
            max_real_voices: 3,
            radius: 0.0,
            max_within_radius: 0,
            reserved_real_voices: 0,
        },
    ];
    vm.group_count = groups.len() as u32;
    vm.groups = groups.as_ptr();
    let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
    assert!(!engine.is_null());
    let asset = load_pcm_wav(engine, "loop", &samples);
    let reserved_name = CString::new("Reserved").unwrap();
    let borrow_name = CString::new("Borrow").unwrap();
    let ids = [asset];
    let reserved_desc = event_desc(&reserved_name, &ids, 1, 1.0, 10);
    let borrow_desc = event_desc(&borrow_name, &ids, 1, 1.0, 200);
    let mut event = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group(
                engine,
                &reserved_desc,
                1,
                true,
                &mut event,
            )
        },
        KOKORO_OK
    );
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group(engine, &borrow_desc, 2, true, &mut event)
        },
        KOKORO_OK
    );
    let b1 = unsafe { kokoro_engine_play_event(engine, borrow_name.as_ptr()) };
    let b2 = unsafe { kokoro_engine_play_event(engine, borrow_name.as_ptr()) };
    assert!(b1 > 0 && b2 > 0);
    render_frames(engine, 1);
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (2, 0));
    let _ = poll_events(engine);

    // Group 1's reserved slot is claimed by displacing a borrowable group 2 loop.
    let reserved = unsafe { kokoro_engine_play_event(engine, reserved_name.as_ptr()) };
    assert!(reserved > 0);
    render_frames(engine, 1);
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (2, 1));
    let events = poll_events(engine);
    assert!(
        events
            .iter()
            .any(|&(handle, kind, _)| kind == 9 && (handle == b1 || handle == b2))
    );
    assert!(
        !events
            .iter()
            .any(|&(handle, kind, _)| handle == reserved && kind == 9)
    );
    let mut engine_stats = KokoroStats::default();
    assert_eq!(
        unsafe { kokoro_engine_stats(engine, &mut engine_stats) },
        KOKORO_OK
    );
    assert_eq!(engine_stats.stolen_voices, 0);
    unsafe { kokoro_engine_destroy(engine) };

    // A Kill-policy candidate cannot borrow another group's unused reserved slot.
    let mut cfg = kokoro_engine_config_default();
    cfg.max_voices = 1;
    let mut vm = kokoro_voice_management_config_default(2);
    let groups = [KokoroVoiceGroupBudget {
        id: 3,
        max_real_voices: 1,
        radius: 0.0,
        max_within_radius: 0,
        reserved_real_voices: 1,
    }];
    vm.group_count = 1;
    vm.groups = groups.as_ptr();
    let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
    assert!(!engine.is_null());
    let asset = load_pcm_wav(engine, "loop", &samples);
    let strict_name = CString::new("Strict").unwrap();
    let reserved_name = CString::new("Reserved").unwrap();
    let ids = [asset];
    let strict_desc = event_desc(&strict_name, &ids, 1, 1.0, 128);
    let reserved_desc = event_desc(&reserved_name, &ids, 1, 1.0, 128);
    let mut policy = kokoro_event_voice_policy_default();
    policy.over_limit = 1;
    let mut event = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group_and_policy(
                engine,
                &strict_desc,
                4,
                true,
                &policy,
                &mut event,
            )
        },
        KOKORO_OK
    );
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group(
                engine,
                &reserved_desc,
                3,
                true,
                &mut event,
            )
        },
        KOKORO_OK
    );
    let rejected = unsafe { kokoro_engine_play_event(engine, strict_name.as_ptr()) };
    assert!(rejected > 0);
    render_frames(engine, 1);
    assert!(
        poll_events(engine)
            .iter()
            .any(|&(handle, kind, _)| handle == rejected && kind == 1)
    );
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (0, 0));

    let reserved = unsafe { kokoro_engine_play_event(engine, reserved_name.as_ptr()) };
    assert!(reserved > 0);
    render_frames(engine, 1);
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (1, 0));
    unsafe { kokoro_engine_destroy(engine) };
}

#[test]
fn ffi_event_policy_controls_below_threshold_and_over_limit_behavior() {
    let samples = vec![0.25_f32; 2_000];
    for (below, expected_real, expected_virtual, audible, rejected) in [
        (0u32, 1u32, 0u32, true, false),
        (1, 0, 0, false, true),
        (2, 0, 1, false, false),
    ] {
        let mut cfg = kokoro_engine_config_default();
        cfg.max_voices = 1;
        let mut vm = kokoro_voice_management_config_default(2);
        vm.virtualize_below_db = -20.0;
        vm.realize_above_db = -10.0;
        let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
        assert!(!engine.is_null());
        let asset = load_pcm_wav(engine, "quiet", &samples);
        let name = CString::new("Quiet").unwrap();
        let ids = [asset];
        let desc = event_desc(&name, &ids, 1, 0.05, 128);
        let mut policy = kokoro_event_voice_policy_default();
        policy.below_threshold = below;
        let mut event = 0u64;
        assert_eq!(
            unsafe {
                kokoro_engine_register_event_with_voice_group_and_policy(
                    engine, &desc, 0, false, &policy, &mut event,
                )
            },
            KOKORO_OK
        );
        let handle = unsafe { kokoro_engine_play_event(engine, name.as_ptr()) };
        assert!(handle > 0);
        let pcm = render_frames(engine, 64);
        let stats = vm_stats(engine);
        assert_eq!(
            (stats.real_voices, stats.virtual_voices),
            (expected_real, expected_virtual),
            "below_threshold={below}"
        );
        assert_eq!(
            pcm.iter().any(|sample| sample.abs() > 0.005),
            audible,
            "below_threshold={below}"
        );
        let events = poll_events(engine);
        let rejected_event = events
            .iter()
            .find(|&&(event_handle, kind, _)| event_handle == handle && kind == 1)
            .copied();
        if rejected {
            // BelowThreshold = 11: Kill rejects a new quiet request directly.
            assert_eq!(
                rejected_event,
                Some((handle, 1, 11)),
                "below_threshold={below}"
            );
            let mut engine_stats = KokoroStats::default();
            assert_eq!(
                unsafe { kokoro_engine_stats(engine, &mut engine_stats) },
                KOKORO_OK
            );
            assert_eq!(engine_stats.rejected_plays, 1);
            assert_eq!(engine_stats.total_plays, 0);
            assert_eq!(engine_stats.completed_voices, 0);
        } else {
            assert_eq!(rejected_event, None, "below_threshold={below}");
        }
        unsafe { kokoro_engine_destroy(engine) };
    }

    for (over_limit, rejected, expected_virtual) in [(1u32, true, 0u32), (2, false, 1)] {
        let mut cfg = kokoro_engine_config_default();
        cfg.max_voices = 1;
        let vm = kokoro_voice_management_config_default(2);
        let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
        assert!(!engine.is_null());
        let asset = load_pcm_wav(engine, "loop", &samples);
        let blocker_name = CString::new("Blocker").unwrap();
        let target_name = CString::new("Target").unwrap();
        let ids = [asset];
        let blocker_desc = event_desc(&blocker_name, &ids, 1, 1.0, 200);
        let target_desc = event_desc(&target_name, &ids, 1, 1.0, 100);
        let mut event = 0u64;
        assert_eq!(
            unsafe {
                kokoro_engine_register_event_with_voice_group(
                    engine,
                    &blocker_desc,
                    0,
                    false,
                    &mut event,
                )
            },
            KOKORO_OK
        );
        let mut policy = kokoro_event_voice_policy_default();
        policy.over_limit = over_limit;
        assert_eq!(
            unsafe {
                kokoro_engine_register_event_with_voice_group_and_policy(
                    engine,
                    &target_desc,
                    0,
                    false,
                    &policy,
                    &mut event,
                )
            },
            KOKORO_OK
        );
        let blocker = unsafe { kokoro_engine_play_event(engine, blocker_name.as_ptr()) };
        assert!(blocker > 0);
        render_frames(engine, 64);
        let _ = poll_events(engine);
        let target = unsafe { kokoro_engine_play_event(engine, target_name.as_ptr()) };
        assert!(target > 0);
        render_frames(engine, 64);
        let stats = vm_stats(engine);
        assert_eq!(
            (stats.real_voices, stats.virtual_voices),
            (1, expected_virtual)
        );
        let events = poll_events(engine);
        assert_eq!(
            events
                .iter()
                .any(|&(handle, kind, _)| handle == target && kind == 1),
            rejected,
            "over_limit={over_limit}"
        );
        unsafe { kokoro_engine_destroy(engine) };
    }
}

#[test]
fn ffi_managed_mode_keeps_real_slot_holder_on_equal_score() {
    let samples = vec![0.25_f32; 2_000];
    let mut cfg = kokoro_engine_config_default();
    cfg.max_voices = 1;
    let vm = kokoro_voice_management_config_default(3);
    let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
    assert!(!engine.is_null());
    let asset = load_pcm_wav(engine, "loop", &samples);
    let holder_name = CString::new("Holder").unwrap();
    let challenger_name = CString::new("Challenger").unwrap();
    let strict_name = CString::new("Strict").unwrap();
    let ids = [asset];
    let holder_desc = event_desc(&holder_name, &ids, 1, 1.0, 128);
    let challenger_desc = event_desc(&challenger_name, &ids, 1, 1.0, 128);
    let strict_desc = event_desc(&strict_name, &ids, 1, 1.0, 128);
    let mut event = 0u64;
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group(
                engine,
                &holder_desc,
                0,
                false,
                &mut event,
            )
        },
        KOKORO_OK
    );
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group(
                engine,
                &challenger_desc,
                0,
                false,
                &mut event,
            )
        },
        KOKORO_OK
    );
    let mut strict_policy = kokoro_event_voice_policy_default();
    strict_policy.over_limit = 1;
    assert_eq!(
        unsafe {
            kokoro_engine_register_event_with_voice_group_and_policy(
                engine,
                &strict_desc,
                0,
                false,
                &strict_policy,
                &mut event,
            )
        },
        KOKORO_OK
    );

    let holder = unsafe { kokoro_engine_play_event(engine, holder_name.as_ptr()) };
    assert!(holder > 0);
    render_frames(engine, 64);
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (1, 0));
    let _ = poll_events(engine);

    // Same priority, gain and loop policy: the challenge is admitted virtual,
    // while the existing real-slot holder keeps rendering.
    let challenger = unsafe { kokoro_engine_play_event(engine, challenger_name.as_ptr()) };
    assert!(challenger > 0);
    render_frames(engine, 64);
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (1, 1));
    let events = poll_events(engine);
    assert!(
        !events
            .iter()
            .any(|&(handle, kind, _)| handle == holder && kind == 9),
        "equal-score challenger virtualized the real-slot holder"
    );
    assert!(
        events
            .iter()
            .any(|&(handle, kind, _)| handle == challenger && kind == 9)
    );

    // A non-virtualizable equal-score challenger is rejected instead of
    // displacing the real-slot holder.
    let strict = unsafe { kokoro_engine_play_event(engine, strict_name.as_ptr()) };
    assert!(strict > 0);
    render_frames(engine, 64);
    let stats = vm_stats(engine);
    assert_eq!((stats.real_voices, stats.virtual_voices), (1, 1));
    let events = poll_events(engine);
    assert!(
        !events
            .iter()
            .any(|&(handle, kind, _)| handle == holder && kind == 9),
        "strict equal-score challenger virtualized the real-slot holder"
    );
    assert!(
        events
            .iter()
            .any(|&(handle, kind, _)| handle == strict && kind == 1)
    );
    unsafe { kokoro_engine_destroy(engine) };
}

#[test]
fn ffi_finite_frozen_policy_requires_a_virtual_timeout() {
    let mut cfg = kokoro_engine_config_default();
    cfg.max_voices = 1;
    let vm = kokoro_voice_management_config_default(2);
    let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
    assert!(!engine.is_null());
    let ids = [load_pcm_wav(engine, "short", &[0.25; 48])];
    let name = CString::new("finite").unwrap();
    let desc = event_desc(&name, &ids, 0, 1., 128);
    for policy_code in [0, 1] {
        let mut policy = kokoro_event_voice_policy_default();
        policy.on_realize = policy_code;
        let mut event = 0;
        assert_eq!(
            unsafe {
                kokoro_engine_register_event_with_voice_group_and_policy(
                    engine, &desc, 0, false, &policy, &mut event,
                )
            },
            KOKORO_ERR_INVALID
        );
    }
    unsafe { kokoro_engine_destroy(engine) };
}

#[test]
fn ffi_event_policy_on_realize_selects_restored_source_position() {
    let mut samples = vec![0.25_f32; 500];
    samples.extend(vec![0.5_f32; 500]);
    samples.extend(vec![0.75_f32; 1_000]);

    let restored_sample = |on_realize: u32, replace: bool| {
        let mut cfg = kokoro_engine_config_default();
        cfg.max_voices = 1;
        let mut vm = kokoro_voice_management_config_default(2);
        vm.realize_fade_ms = 0.0;
        let engine = unsafe { kokoro_engine_create_with_voice_management(&cfg, &vm) };
        assert!(!engine.is_null());
        let asset = load_pcm_wav(engine, "loop", &samples);
        let name = CString::new("Policy.Loop").unwrap();
        let ids = [asset];
        let desc = event_desc(&name, &ids, 1, 1.0, 128);
        let mut policy = kokoro_event_voice_policy_default();
        policy.on_realize = on_realize;
        let mut event = 0u64;
        if replace {
            assert_eq!(
                unsafe { kokoro_engine_register_event(engine, &desc, &mut event) },
                KOKORO_OK
            );
            assert_eq!(
                unsafe {
                    kokoro_engine_replace_event_with_voice_group_and_policy(
                        engine, &desc, 0, false, &policy, &mut event,
                    )
                },
                KOKORO_OK
            );
        } else {
            assert_eq!(
                unsafe {
                    kokoro_engine_register_event_with_voice_group_and_policy(
                        engine, &desc, 0, false, &policy, &mut event,
                    )
                },
                KOKORO_OK
            );
        }
        let handle = unsafe { kokoro_engine_play_event(engine, name.as_ptr()) };
        assert!(handle > 0);
        render_frames(engine, 900);
        assert_eq!(
            unsafe { kokoro_engine_virtualize_voice(engine, handle) },
            KOKORO_OK
        );
        render_frames(engine, 500);
        assert_eq!(vm_stats(engine).virtual_voices, 1);
        assert_eq!(
            unsafe { kokoro_engine_realize_voice(engine, handle) },
            KOKORO_OK
        );
        let pcm = render_frames(engine, 64);
        let stats = vm_stats(engine);
        assert_eq!((stats.real_voices, stats.virtual_voices), (1, 0));
        let sample = pcm[10 * 2];
        unsafe { kokoro_engine_destroy(engine) };
        sample
    };

    let restarted = restored_sample(0, false);
    let resumed = restored_sample(1, true);
    let elapsed = restored_sample(2, false);
    assert!((restarted - 0.25).abs() < 0.05, "restarted {restarted}");
    assert!((resumed - 0.5).abs() < 0.05, "resumed {resumed}");
    assert!((elapsed - 0.75).abs() < 0.05, "elapsed {elapsed}");
}

#[test]
fn builtin_bank_obeys_feature_and_tap_budget() {
    unsafe {
        assert_eq!(
            kokoro_engine_enable_builtin_hrtf(ptr::null_mut(), 256),
            KOKORO_ERR_NULL
        );
        for (sample_rate, taps) in [(44100, 166), (48000, 128), (96000, 63)] {
            let engine = kokoro_engine_create(&KokoroEngineConfig {
                sample_rate,
                max_voices: 2,
                ..Default::default()
            });
            assert!(!engine.is_null());
            let budget = taps * 2;
            assert_eq!(
                kokoro_engine_enable_builtin_hrtf_limited(engine, budget, 0),
                KOKORO_ERR_INVALID
            );
            if cfg!(feature = "builtin-hrtf") {
                assert_eq!(
                    kokoro_engine_enable_builtin_hrtf_limited(engine, budget, 1),
                    KOKORO_OK
                );
                assert_eq!(
                    kokoro_engine_enable_builtin_hrtf(engine, budget - 1),
                    KOKORO_ERR_CAPACITY
                );
                assert_eq!(kokoro_engine_enable_builtin_hrtf(engine, budget), KOKORO_OK);
                assert_eq!(kokoro_engine_set_binaural(engine, false, 0), KOKORO_OK);
            } else {
                assert_eq!(
                    kokoro_engine_enable_builtin_hrtf(engine, budget),
                    KOKORO_ERR_INVALID
                );
            }
            kokoro_engine_destroy(engine);
        }
    }
}

#[test]
fn builtin_feedback_is_opt_in_and_rejected_updates_keep_settings() {
    unsafe {
        let engine = kokoro_engine_create(&KokoroEngineConfig {
            max_voices: 4,
            ..Default::default()
        });
        assert!(!engine.is_null());
        let mut stats = KokoroBinauralStats::default();
        assert_eq!(
            kokoro_engine_binaural_stats(engine, ptr::null_mut()),
            KOKORO_ERR_NULL
        );
        assert_eq!(kokoro_engine_binaural_stats(engine, &mut stats), KOKORO_OK);
        assert_eq!(stats.voice_limit, 0);
        let choose =
            |lo, hi, p| kokoro_engine_enable_builtin_hrtf_adaptive(engine, 4 * 128, lo, hi, p);
        for (lo, hi, p) in [
            (0, 4, 60),
            (4, 3, 60),
            (1, 5, 60),
            (1, 4, 9),
            (1, 4, 91),
            (1, 4, 316),
        ] {
            assert_eq!(choose(lo, hi, p), KOKORO_ERR_INVALID);
        }
        if cfg!(feature = "builtin-hrtf") {
            assert_eq!(choose(1, 4, 60), KOKORO_OK);
            let mut pcm = [0.; 1024];
            assert_eq!(
                kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 512),
                512
            );
            assert_eq!(
                kokoro_engine_enable_builtin_hrtf_adaptive(engine, 4 * 128 - 1, 1, 2, 40),
                KOKORO_ERR_CAPACITY
            );
            assert_eq!(
                kokoro_engine_render_interleaved(engine, pcm.as_mut_ptr(), 512),
                512
            );
            assert_eq!(kokoro_engine_binaural_stats(engine, &mut stats), KOKORO_OK);
            assert_eq!((stats.voice_limit, stats.target_percent), (4, 60));
        } else {
            assert_eq!(choose(1, 4, 60), KOKORO_ERR_INVALID);
        }
        kokoro_engine_destroy(engine);
    }
}
