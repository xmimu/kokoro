use std::io::Cursor;
use std::time::{Duration, Instant};

use kokoro_engine::{
    ClipDefinition, EngineConfig, EngineControl, EngineRenderer, EventDefinition, LoopMode,
    ParameterMapping, PlayOptions, RealizePolicy, VoiceEventKind, VoiceManagementConfig,
    VoiceParameterTarget, VoicePolicy, create_engine_with_voice_management,
};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn audio(max_block_size: usize) -> AudioConfig {
    AudioConfig {
        sample_rate: 48_000,
        channels: 1,
        max_block_size,
    }
}

fn render(renderer: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut samples = vec![0.0; frames];
    renderer.render_interleaved(&mut samples);
    samples
}

fn register_constant(
    control: &EngineControl,
    name: &str,
    value: f32,
    frames: usize,
    mode: LoopMode,
    priority: u8,
) {
    let asset = control
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, frames, vec![value; frames]),
            48_000,
        )
        .unwrap();
    control
        .register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
                .with_loop_mode(mode)
                .with_fades(0.0, 0.0)
                .with_priority(priority),
        )
        .unwrap();
}

#[test]
fn cancel_virtualizing_reverses_from_the_current_gain() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 5.0;
    management.realize_fade_ms = 5.0;
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::new(audio(64)).with_max_voices(1),
        management,
    )
    .unwrap();
    register_constant(&c, "loop", 0.5, 32, LoopMode::Loop, 128);
    let handle = c.play_event("loop").unwrap();
    assert!(render(&mut r, 64).iter().all(|&x| (x - 0.5).abs() < 1e-5));

    c.virtualize_voice(handle).unwrap();
    let fade_out = render(&mut r, 64);
    let last_before_cancel = *fade_out.last().unwrap();
    assert!((last_before_cancel - 0.5 * 177.0 / 240.0).abs() < 1e-4);

    c.realize_voice(handle).unwrap();
    let fade_in = render(&mut r, 240);
    let from = 176.0 / 240.0;
    let expected_first = 0.5 * (from + (1.0 - from) / 240.0);
    assert!(
        (fade_in[0] - expected_first).abs() < 1e-4,
        "first sample after cancel was {}, expected {expected_first}",
        fade_in[0]
    );
    assert!(
        (last_before_cancel - fade_in[0]).abs() < 0.005,
        "cancel jumped from {last_before_cancel} to {}",
        fade_in[0]
    );
    assert!(
        fade_in.windows(2).all(|pair| pair[1] >= pair[0] - 1e-5),
        "reverse fade must rise monotonically"
    );
    assert!((fade_in[239] - 0.5).abs() < 1e-4);
}

#[test]
fn virtualize_fade_parks_at_remaining_and_allows_recovery_inside_block() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 5.0;
    management.realize_fade_ms = 0.0;
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::new(audio(64)).with_max_voices(1),
        management,
    )
    .unwrap();
    register_constant(&c, "target", 0.5, 32, LoopMode::Loop, 200);
    register_constant(&c, "other", 0.25, 32, LoopMode::Loop, 10);
    let target = c.play_event("target").unwrap();
    let _other = c.play_event("other").unwrap();
    let _ = render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 1);

    c.virtualize_voice(target).unwrap();
    // 240-frame fade starts at sample 64 and ends at sample 304, 48 frames
    // into the fourth 64-frame block. The waiting voice resumes for the
    // remaining 16 output frames of that same block.
    let out = render(&mut r, 256);
    let tail = &out[240..256];
    assert!(
        tail.iter().all(|&x| (x - 0.25).abs() < 1e-4),
        "expected parked voice to resume inside block, got {tail:?}"
    );
    assert_eq!(c.stats().virtual_voices, 1);
}

fn pitch_sample(blocked: bool) -> f32 {
    let mut management = VoiceManagementConfig::new(2);
    management.realize_fade_ms = 0.0;
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::new(audio(64)).with_max_voices(1),
        management,
    )
    .unwrap();
    // A ramp reads out the exact source cursor even under a wide anti-alias
    // filter. A step would measure FIR overshoot instead of pitch clamping.
    let samples: Vec<f32> = (0..3200)
        .map(|i| 0.75 + (i as f32 - 1616.) / 8192.)
        .collect();
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, samples.len(), samples),
            48_000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("travel", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Once)
            .with_fades(0.0, 0.0)
            .with_pitch(16.0)
            .with_over_limit(VoicePolicy::Virtualize)
            .with_on_realize(RealizePolicy::PlayFromElapsedTime)
            .with_priority(100)
            .with_parameter_mapping(ParameterMapping::new(
                "SpeedScale",
                VoiceParameterTarget::Pitch,
                0.0,
                1.0,
                1.0,
                0.5,
            )),
    )
    .unwrap();
    c.set_parameter("SpeedScale", 1.0).unwrap();
    if blocked {
        register_constant(&c, "blocker", 0.1, 32, LoopMode::Loop, 200);
        let blocker = c.play_event("blocker").unwrap();
        let _travel = c
            .play_event_with("travel", PlayOptions::new().with_pitch(2.0))
            .unwrap();
        let _ = render(&mut r, 101);
        assert_eq!(c.stats().virtual_voices, 1);
        c.stop_immediately(blocker).unwrap();
        render(&mut r, 1)[0]
    } else {
        let _travel = c
            .play_event_with("travel", PlayOptions::new().with_pitch(2.0))
            .unwrap();
        // Both paths must sample the same cursor (101 * 16 = 1616).
        render(&mut r, 102)[101]
    }
}

#[test]
fn virtual_and_real_pitch_clamp_after_combining_all_factors() {
    let real = pitch_sample(false);
    let virtualized = pitch_sample(true);
    assert!((real - 0.75).abs() < 1e-5, "real sample was {real}");
    assert!(
        (virtualized - real).abs() < 1e-5,
        "virtual sample {virtualized} diverged from real {real}"
    );
}

fn wav_constant(frames: usize, value: f32) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
        let sample = (value * i16::MAX as f32) as i16;
        for _ in 0..frames {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn stopping_underrunning_stream_fades_on_the_output_clock() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 0.0;
    management.realize_fade_ms = 0.0;
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::new(audio(64)).with_max_voices(1),
        management,
    )
    .unwrap();
    c.configure_streams_with_bandwidth(1, 12_000).unwrap();
    let id = c
        .load_asset_bytes_streaming("stream", &wav_constant(48_000, 0.5), Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("stream", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_fades(0.0, 0.0)
            .with_priority(100),
    )
    .unwrap();
    register_constant(&c, "blocker", 0.25, 32, LoopMode::Loop, 10);
    let stream = c.play_event("stream").unwrap();
    let _blocker = c.play_event("blocker").unwrap();
    let _ = render(&mut r, 4_096);
    assert!(
        c.stats().stream_underruns > 0,
        "stream should be starved before stopping"
    );
    assert_eq!(c.stats().virtual_voices, 1);

    c.stop_with_fade(stream, 5.0).unwrap();
    let _ = render(&mut r, 239);
    assert_eq!(c.stats().completed_voices, 0);
    let _ = render(&mut r, 1);
    assert_eq!(c.stats().completed_voices, 1);
    let deadline = Instant::now() + Duration::from_secs(1);
    while c.stream_usage() != (0, 0) {
        c.maintain();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn virtualizing_underrunning_stream_fades_on_the_output_clock() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 5.0;
    management.realize_fade_ms = 0.0;
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::new(audio(64)).with_max_voices(1),
        management,
    )
    .unwrap();
    c.configure_streams_with_bandwidth(1, 12_000).unwrap();
    let id = c
        .load_asset_bytes_streaming("stream", &wav_constant(48_000, 0.5), Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("stream", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_fades(0.0, 0.0)
            .with_priority(100),
    )
    .unwrap();
    register_constant(&c, "blocker", 0.25, 32, LoopMode::Loop, 10);
    let stream = c.play_event("stream").unwrap();
    let _blocker = c.play_event("blocker").unwrap();
    let _ = render(&mut r, 4_096);
    assert!(c.stats().stream_underruns > 0);
    assert_eq!(c.stats().virtual_voices, 1);

    c.virtualize_voice(stream).unwrap();
    let _ = render(&mut r, 239);
    let before: Vec<_> = std::iter::from_fn(|| c.poll_voice_event()).collect();
    assert!(
        !before
            .iter()
            .any(|e| e.handle == stream && e.kind == VoiceEventKind::Virtualized)
    );
    let _ = render(&mut r, 1);
    let after: Vec<_> = std::iter::from_fn(|| c.poll_voice_event()).collect();
    assert!(
        after
            .iter()
            .any(|e| e.handle == stream && e.kind == VoiceEventKind::Virtualized),
        "expected the stream voice to park after 240 output frames of underrun"
    );
    c.stop_all_with_fade(0.0).unwrap();
    let _ = render(&mut r, 1);
    let deadline = Instant::now() + Duration::from_secs(1);
    while c.stream_usage() != (0, 0) {
        c.maintain();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}
