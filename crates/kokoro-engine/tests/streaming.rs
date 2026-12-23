use std::f32::consts::PI;
use std::io::Cursor;
use std::time::{Duration, Instant};

use kokoro_engine::{
    ClipDefinition, EngineConfig, EngineError, EventDefinition, LoopMode, SelectionMode,
    create_engine,
};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, VoiceHandle};

fn audio_config() -> AudioConfig {
    AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 256,
    }
}

fn wav_bytes(channels: u16, frames: usize, frequency: f32, amplitude: f32) -> Vec<u8> {
    let sample_rate = 48_000u32;
    let mut cursor = Cursor::new(Vec::new());
    {
        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for frame in 0..frames {
            let sample =
                amplitude * (2.0 * PI * frequency * frame as f32 / sample_rate as f32).sin();
            let value = (sample * i16::MAX as f32) as i16;
            for _ in 0..channels {
                writer.write_sample(value).unwrap();
            }
        }
        writer.finalize().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn streaming_asset_plays_once_and_finishes() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(2, 4_800, 660.0, 0.5);
    let asset_id = control
        .load_asset_bytes_streaming("stream_once.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert!(asset.is_streaming());
    assert!(asset.decoded_buffer().is_none());
    assert!(asset.streaming_source().is_some());
    assert_eq!(asset.metadata.channels, 2);
    assert_eq!(asset.metadata.sample_rate, 48_000);

    let event = EventDefinition::new("Stream.Once", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Once").unwrap();
    assert!(handle.raw() > 0);

    let mut out = AudioBuffer::new(2, 256);
    let mut peak = 0.0_f32;
    let mut rendered_frames = 0usize;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        renderer.render_planar(&mut out);
        peak = peak.max(out.peak());
        rendered_frames += out.frames();
        control.maintain();
        let stats = control.stats();
        if stats.active_voices == 0 {
            assert_eq!(stats.completed_voices, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "streaming voice did not finish; rendered {rendered_frames} frames, peak {peak}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(peak > 0.2, "expected audible streaming output, peak={peak}");
    let stats = control.stats();
    assert_eq!(stats.dropped_commands, 0);
    assert_eq!(stats.rejected_plays, 0);
}

#[test]
fn streaming_loop_can_be_stopped() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(1, 2_400, 440.0, 0.5);
    let asset_id = control
        .load_asset_bytes_streaming("stream_loop.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Loop", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Loop").unwrap();

    let mut out = AudioBuffer::new(2, 256);
    let mut total_frames = 0usize;
    let mut late_peak = 0.0_f32;
    for block in 0..80 {
        renderer.render_planar(&mut out);
        control.maintain();
        total_frames += out.frames();
        if block >= 60 {
            late_peak = late_peak.max(out.peak());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(total_frames > 2_400 * 4);
    assert!(
        late_peak > 0.05,
        "stream should keep looping, late peak {late_peak}"
    );
    assert_eq!(control.stats().active_voices, 1);

    control.stop_immediately(handle).unwrap();
    for _ in 0..8 {
        renderer.render_planar(&mut out);
        control.maintain();
        std::thread::sleep(Duration::from_millis(1));
    }
    let stats = control.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.completed_voices, 1);
}

#[test]
fn streaming_clip_selection_uses_switch_state() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(1, 4_800, 550.0, 0.5);
    let asset_id = control
        .load_asset_bytes_streaming("stream_switch.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Switch", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset).with_switch("Surface", "Metal"))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();

    control.set_switch("Surface", "Wood").unwrap();
    let _ = control.play_event("Stream.Switch").unwrap();
    let mut out = AudioBuffer::new(2, 256);
    renderer.render_planar(&mut out);
    control.maintain();
    let stats = control.stats();
    assert_eq!(stats.rejected_plays, 1);
    assert_eq!(stats.active_voices, 0);

    control.set_switch("Surface", "Metal").unwrap();
    let _ = control.play_event("Stream.Switch").unwrap();
    let mut peak = 0.0_f32;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        renderer.render_planar(&mut out);
        peak = peak.max(out.peak());
        control.maintain();
        let stats = control.stats();
        if stats.active_voices == 0 {
            assert_eq!(stats.completed_voices, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "switch streaming voice did not finish"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(peak > 0.2, "expected audible output, peak={peak}");
}

#[test]
fn loads_streaming_asset_from_file() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.wav"
    );
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let asset_id = control.load_asset_file_streaming(path).unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert!(asset.is_streaming());
    assert_eq!(asset.metadata.original_sample_rate, 44_100);
    assert_eq!(asset.metadata.sample_rate, 48_000);
    assert_eq!(asset.metadata.channels, 1);
    assert!(asset.metadata.frames > 40_000);

    let event = EventDefinition::new("Stream.File", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    control.play_event("Stream.File").unwrap();
    let mut out = AudioBuffer::new(2, 256);
    let mut peak = 0.0_f32;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        renderer.render_planar(&mut out);
        peak = peak.max(out.peak());
        control.maintain();
        let stats = control.stats();
        if stats.active_voices == 0 {
            assert_eq!(stats.completed_voices, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "file stream did not finish; peak={peak}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(peak > 0.3, "expected audible output, peak={peak}");
}

fn wav_constant_segments(segments: &[(usize, f32)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        for &(frames, value) in segments {
            let sample = (value * i16::MAX as f32) as i16;
            for _ in 0..frames {
                writer.write_sample(sample).unwrap();
            }
        }
        writer.finalize().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn streaming_voice_seek_restarts_at_position() {
    let (control, mut renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_constant_segments(&[(48_000, 0.25), (48_000, 0.75)]);
    let asset_id = control
        .load_asset_bytes_streaming("stream_seek.wav", &bytes, Some("wav"))
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("Stream.Seek", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Once)
        .with_fades(0.0, 0.0);
    control.register_event(event).unwrap();
    let handle = control.play_event("Stream.Seek").unwrap();

    let mut out = AudioBuffer::new(2, 256);
    renderer.render_planar(&mut out);
    assert!((out.sample(0, 32) - 0.25).abs() < 0.02);

    control.seek_voice(handle, 1.0).unwrap();
    renderer.render_planar(&mut out);
    assert!(
        (out.sample(0, 32) - 0.75).abs() < 0.02,
        "expected 0.75 after seek, got {}",
        out.sample(0, 32)
    );

    control.seek_voice(handle, 0.0).unwrap();
    renderer.render_planar(&mut out);
    assert!(
        (out.sample(0, 32) - 0.25).abs() < 0.02,
        "expected 0.25 after seek back, got {}",
        out.sample(0, 32)
    );

    assert!(matches!(
        control.seek_voice(handle, -1.0),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.seek_voice(VoiceHandle(99_999), 0.0),
        Err(EngineError::InvalidValue(_))
    ));

    control.stop_immediately(handle).unwrap();
    renderer.render_planar(&mut out);
    control.maintain();
    let stats = control.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.dropped_commands, 0);
}

#[test]
fn load_mode_switches_streaming_or_decoded() {
    let (control, _renderer) = create_engine(EngineConfig::new(audio_config())).unwrap();
    let bytes = wav_bytes(1, 480, 440.0, 0.5);
    let decoded = control
        .load_asset_bytes_with_mode(
            "mode_decoded.wav",
            &bytes,
            Some("wav"),
            kokoro_engine::LoadMode::DecompressOnLoad,
        )
        .unwrap();
    let streamed = control
        .load_asset_bytes_with_mode(
            "mode_streamed.wav",
            &bytes,
            Some("wav"),
            kokoro_engine::LoadMode::Streaming,
        )
        .unwrap();
    assert!(!control.asset(decoded).unwrap().is_streaming());
    assert!(control.asset(streamed).unwrap().is_streaming());
}
