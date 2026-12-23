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
