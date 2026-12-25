use std::f32::consts::PI;
use std::io::Cursor;
use std::time::{Duration, Instant};

use kokoro_engine::{
    ClipDefinition, EngineConfig, EngineError, EventDefinition, SelectionMode, create_engine,
};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn audio_config() -> AudioConfig {
    AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 256,
    }
}

fn wav_bytes() -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for frame in 0..4_800 {
            let sample = 0.5 * (2.0 * PI * 440.0 * frame as f32 / 48_000.0).sin();
            writer
                .write_sample((sample * i16::MAX as f32) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }
    cursor.into_inner()
}

fn wait_load(
    control: &kokoro_engine::EngineControl,
    handle: kokoro_engine::AssetLoadHandle,
) -> Result<kokoro_types::AssetId, EngineError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = control.poll_asset_load(handle) {
            return result;
        }
        assert!(Instant::now() < deadline, "async load did not complete");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn cached_requests_need_no_extra_payload_and_are_immediately_pollable() {
    let (c, _r) = create_engine(EngineConfig::default()).unwrap();
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.wav"
    );
    let file = c.load_asset_file(path).unwrap();
    let bytes = wav_bytes();
    let memory = c.load_asset_bytes("test", &bytes, Some("wav")).unwrap();
    c.load_asset_bytes_streaming("stream", &bytes, Some("wav"))
        .unwrap();
    c.set_memory_budget(Some(c.memory_usage_bytes()));
    let h = c
        .load_asset_bytes_async("test", &bytes, Some("wav"))
        .unwrap();
    assert_eq!(c.poll_asset_load(h).unwrap().unwrap(), memory);
    let h = c.load_asset_file_async(path).unwrap();
    assert_eq!(c.poll_asset_load(h).unwrap().unwrap(), file);
    let h = c.load_asset_file_async(path).unwrap();
    assert!(c.cancel_asset_load(h));
    assert!(matches!(
        c.load_asset_bytes_async("stream", &bytes, Some("wav")),
        Err(EngineError::Asset(
            kokoro_assets::AssetError::LoadModeMismatch(_)
        ))
    ));
}

#[test]
fn loads_asset_file_asynchronously() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let path = std::env::temp_dir().join(format!("kokoro_async_load_{}.wav", std::process::id()));
    std::fs::write(&path, wav_bytes()).unwrap();

    let handle = control.load_asset_file_async(&path).unwrap();
    let asset_id = wait_load(&control, handle).unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert_eq!(asset.metadata.sample_rate, 48_000);
    assert_eq!(asset.metadata.channels, 1);
    assert_eq!(asset.frames(), 4_800);

    let event = EventDefinition::new("Async.Tone", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single);
    control.register_event(event).unwrap();
    control.play_event("Async.Tone").unwrap();
    let mut out = AudioBuffer::new(2, 4_800);
    renderer.render_planar(&mut out);
    assert!(out.peak() > 0.4);
    assert_eq!(control.stats().completed_voices, 1);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn loads_asset_bytes_asynchronously() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes();
    let handle = control
        .load_asset_bytes_async("async_bytes.wav", &bytes, Some("wav"))
        .unwrap();
    let asset_id = wait_load(&control, handle).unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert_eq!(asset.frames(), 4_800);
    assert_eq!(control.asset_id("async_bytes.wav"), Some(asset_id));
}

#[test]
fn async_load_reports_missing_file() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let handle = control
        .load_asset_file_async("/definitely/missing/kokoro_async.wav")
        .unwrap();
    let result = wait_load(&control, handle);
    assert!(matches!(result, Err(EngineError::Asset(_))));
}

#[test]
fn engine_memory_budget_limits_registration() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    control.set_memory_budget(Some(300));
    let buffer = AudioBuffer::from_planar(1, 100, vec![0.1; 100]); // 400 bytes
    let result = control.register_asset_buffer(Some("too_big".into()), buffer, 48_000);
    assert!(matches!(result, Err(EngineError::Asset(_))));
    assert_eq!(control.memory_usage_bytes(), 0);

    control.set_memory_budget(Some(1_000));
    let id = control
        .register_asset_buffer(
            Some("fits".into()),
            AudioBuffer::from_planar(1, 100, vec![0.1; 100]),
            48_000,
        )
        .unwrap();
    assert_eq!(control.memory_usage_bytes(), 400);
    control.unload_asset(id);
    assert_eq!(control.memory_usage_bytes(), 0);
    control.set_memory_budget(None);
}

#[test]
fn async_resampling_preserves_source_rate() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let handle = control
        .load_asset_bytes_async(
            "44k",
            include_bytes!("../../../testdata/tone_440_1s.wav"),
            Some("wav"),
        )
        .unwrap();
    let asset = control.asset(wait_load(&control, handle).unwrap()).unwrap();
    assert_eq!(asset.metadata.original_sample_rate, 44_100);
    assert_eq!(asset.metadata.sample_rate, 48_000);
}

#[test]
fn async_and_sync_frame_counts_agree_for_fractional_conversions() {
    for (rate, frames) in [
        (44100, 96),
        (96000, 3),
        (192000, 5),
        (44100, 44100),
        (8000, 245),
    ] {
        let (c, _r) = create_engine(EngineConfig::new(audio_config())).unwrap();
        let mut wav = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..frames {
            writer.write_sample((i % 50) as i16 * 300).unwrap();
        }
        writer.finalize().unwrap();
        let bytes = wav.into_inner();
        let sync = c.load_asset_bytes("sync", &bytes, Some("wav")).unwrap();
        let work = c
            .load_asset_bytes_async("async", &bytes, Some("wav"))
            .unwrap();
        let other = wait_load(&c, work).unwrap();
        let a = c.asset(sync).unwrap().decoded_buffer().unwrap();
        let b = c.asset(other).unwrap().decoded_buffer().unwrap();
        assert_eq!(a.frames(), b.frames(), "{rate} Hz {frames} frames");
        assert!(
            a.samples()
                .iter()
                .zip(b.samples())
                .all(|(a, b)| (a - b).abs() < 1e-5)
        );
    }
}

#[test]
fn pending_loads_are_bounded_and_can_be_cancelled() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes();
    let handles: Vec<_> = (0..16)
        .map(|i| {
            control
                .load_asset_bytes_async(&format!("load{i}"), &bytes, Some("wav"))
                .unwrap()
        })
        .collect();
    assert!(matches!(
        control.load_asset_bytes_async("overflow", &bytes, Some("wav")),
        Err(EngineError::CapacityExceeded(_))
    ));
    assert!(control.cancel_asset_load(handles[0]));
    assert!(!control.cancel_asset_load(handles[0]));
    assert!(
        control
            .load_asset_bytes_async("replacement", &bytes, Some("wav"))
            .is_ok()
    );
    for handle in handles.into_iter().skip(1) {
        control.cancel_asset_load(handle);
    }
}
