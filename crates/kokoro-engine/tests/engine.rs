use std::f32::consts::PI;
use std::sync::Arc;

use kokoro_engine::{
    ClipDefinition, ConcurrencyMode, EngineConfig, EngineControl, EngineError, EngineRenderer,
    EventDefinition, LoopMode, PlayOptions, SelectionMode, create_engine,
};
use kokoro_spatial::{AttenuationModel, Listener, SpatialConfig};
use kokoro_types::{AudioBuffer, AudioConfig, BusId, VoiceHandle};

fn config(max_voices: usize) -> EngineConfig {
    let audio = AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 256,
    };
    EngineConfig::new(audio).with_max_voices(max_voices)
}

fn sine_buffer(freq: f32, amplitude: f32, frames: usize, sample_rate: u32) -> AudioBuffer {
    let mut data = Vec::with_capacity(frames);
    for i in 0..frames {
        data.push(amplitude * (2.0 * PI * freq * i as f32 / sample_rate as f32).sin());
    }
    AudioBuffer::from_planar(1, frames, data)
}

fn dc_buffer(value: f32, frames: usize) -> AudioBuffer {
    AudioBuffer::from_planar(1, frames, vec![value; frames])
}

fn register_event(control: &EngineControl, event: EventDefinition) -> kokoro_types::EventId {
    control.register_event(event).expect("register event")
}

fn render(renderer: &mut EngineRenderer, frames: usize) -> AudioBuffer {
    let channels = renderer.audio_config().channels;
    let mut out = AudioBuffer::new(channels, frames);
    renderer.render_planar(&mut out);
    out
}

fn zero_crossings(samples: &[f32]) -> usize {
    samples
        .windows(2)
        .filter(|window| (window[0] <= 0.0) != (window[1] <= 0.0))
        .count()
}

#[test]
fn types_are_send_and_control_is_sync() {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<EngineRenderer>();
    assert_send::<EngineControl>();
    assert_sync::<EngineControl>();
}

#[test]
fn plays_generated_tone_and_finishes() {
    let (control, mut renderer) = create_engine(config(16)).unwrap();
    let asset = control
        .register_asset_buffer(
            Some("tone".into()),
            sine_buffer(440.0, 0.5, 4_800, 48_000),
            48_000,
        )
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Tone", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single);
    register_event(&control, event);

    let handle = control.play_event("SFX.Tone").unwrap();
    assert_eq!(handle.raw(), 1);

    let out = render(&mut renderer, 4_800);
    assert_eq!(out.frames(), 4_800);
    assert_eq!(out.channels(), 2);
    assert!((out.channel(0).iter().cloned().fold(0.0_f32, f32::max) - 0.5).abs() < 0.01);
    assert!(out.peak() > 0.45);
    // 440 Hz over 0.1 seconds => 44 cycles => about 88 zero crossings.
    let crossings = zero_crossings(out.channel(0));
    assert!(
        (crossings as i32 - 88).abs() <= 2,
        "expected ~88 zero crossings, got {crossings}"
    );
    // Left and right are identical for a centered non-spatial mono source.
    assert_eq!(out.channel(0), out.channel(1));

    let stats = control.stats();
    assert_eq!(stats.total_plays, 1);
    assert_eq!(stats.completed_voices, 1);
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.sample_position, 4_800);
    assert!((stats.audio_time_seconds - 0.1).abs() < 1e-4);

    // After the voice finished the output is silent.
    let tail = render(&mut renderer, 512);
    assert!(tail.is_silent(1e-6));
    assert_eq!(control.stats().active_voices, 0);
}

#[test]
fn bus_volume_and_event_gain_stack() {
    let (control, mut renderer) = create_engine(config(16)).unwrap();
    let sfx = control.create_bus("SFX", None).unwrap();
    assert_eq!(control.bus_id("SFX"), Some(sfx));
    control.set_bus_volume(sfx, 0.5).unwrap();

    let asset = control
        .register_asset_buffer(Some("dc".into()), dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", sfx)
        .with_clip(ClipDefinition::new(arc).with_volume(0.5))
        .with_volume(2.0)
        .with_selection(SelectionMode::Single);
    register_event(&control, event);

    // Warm up so the smoothed bus volume has reached 0.5.
    let _ = render(&mut renderer, 512);

    control.play_event("SFX.DC").unwrap();
    let out = render(&mut renderer, 128);
    // 1.0 (dc) * event 2.0 * clip 0.5 * bus 0.5 = 0.5
    assert!(
        (out.sample(0, 64) - 0.5).abs() < 1e-3,
        "got {}",
        out.sample(0, 64)
    );
    assert!((out.sample(1, 64) - 0.5).abs() < 1e-3);

    control.set_bus_mute(sfx, true).unwrap();
    let _ = render(&mut renderer, 64);
    let out = render(&mut renderer, 64);
    assert!(out.is_silent(1e-6));
}

#[test]
fn weighted_and_random_clip_selection() {
    let (control, mut renderer) = create_engine(config(16)).unwrap();
    let a = control
        .register_asset_buffer(None, dc_buffer(0.25, 2_000), 48_000)
        .unwrap();
    let b = control
        .register_asset_buffer(None, dc_buffer(0.75, 2_000), 48_000)
        .unwrap();
    let a = control.asset(a).unwrap();
    let b = control.asset(b).unwrap();

    let weighted = EventDefinition::new("SFX.Weighted", BusId::MASTER)
        .with_clip(ClipDefinition::new(a.clone()).with_weight(0.0))
        .with_clip(ClipDefinition::new(b.clone()).with_weight(1.0))
        .with_selection(SelectionMode::WeightedRandom);
    register_event(&control, weighted);
    control.play_event("SFX.Weighted").unwrap();
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.75).abs() < 1e-3);

    let random = EventDefinition::new("SFX.Random", BusId::MASTER)
        .with_clip(ClipDefinition::new(a))
        .with_clip(ClipDefinition::new(b))
        .with_selection(SelectionMode::Random)
        .with_fades(0.0, 0.0);
    register_event(&control, random);
    let mut saw_low = false;
    let mut saw_high = false;
    for _ in 0..32 {
        control.play_event("SFX.Random").unwrap();
        let out = render(&mut renderer, 64);
        let value = out.sample(0, 10);
        if value < 0.5 {
            saw_low = true;
        } else {
            saw_high = true;
        }
        // Let the voice finish so it does not overlap the next play.
        let _ = render(&mut renderer, 2_000);
    }
    assert!(
        saw_low && saw_high,
        "random selection should produce both clips"
    );
}

#[test]
fn concurrency_reject_and_steal_oldest() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();

    let reject = EventDefinition::new("SFX.Reject", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc.clone()))
        .with_selection(SelectionMode::Single)
        .with_concurrency(1, ConcurrencyMode::Reject)
        .with_loop_mode(LoopMode::Loop);
    register_event(&control, reject);
    control.play_event("SFX.Reject").unwrap();
    let _ = render(&mut renderer, 64);
    control.play_event("SFX.Reject").unwrap();
    let _ = render(&mut renderer, 64);
    let stats = control.stats();
    assert_eq!(stats.active_voices, 1);
    assert_eq!(stats.rejected_plays, 1);

    let steal = EventDefinition::new("SFX.Steal", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_concurrency(1, ConcurrencyMode::StealOldest)
        .with_loop_mode(LoopMode::Loop);
    register_event(&control, steal);
    control.play_event("SFX.Steal").unwrap();
    let _ = render(&mut renderer, 64);
    control.play_event("SFX.Steal").unwrap();
    let _ = render(&mut renderer, 64);
    let stats = control.stats();
    assert_eq!(stats.stolen_voices, 1);
    // One Reject voice plus one Steal voice remain active.
    assert_eq!(stats.active_voices, 2);
}

#[test]
fn global_voice_stealing_prefers_lowest_priority() {
    let (control, mut renderer) = create_engine(config(2)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();

    let low = EventDefinition::new("SFX.Low", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc.clone()))
        .with_selection(SelectionMode::Single)
        .with_priority(10)
        .with_loop_mode(LoopMode::Loop);
    let high = EventDefinition::new("SFX.High", BusId::MASTER)
        .with_clip(ClipDefinition::new(Arc::clone(&arc)))
        .with_selection(SelectionMode::Single)
        .with_priority(200)
        .with_loop_mode(LoopMode::Loop);
    register_event(&control, low);
    register_event(&control, high);

    control.play_event("SFX.Low").unwrap();
    control.play_event("SFX.Low").unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.stats().active_voices, 2);

    // Higher priority steals the oldest low-priority voice.
    control.play_event("SFX.High").unwrap();
    let _ = render(&mut renderer, 64);
    let stats = control.stats();
    assert_eq!(stats.active_voices, 2);
    assert_eq!(stats.stolen_voices, 1);

    // Equal priority steals the oldest voice.
    control.play_event("SFX.Low").unwrap();
    let _ = render(&mut renderer, 64);
    let stats = control.stats();
    assert_eq!(stats.active_voices, 2);
    assert_eq!(stats.stolen_voices, 2);

    // A lower priority play is rejected because every active voice has a
    // strictly higher (or equal? equal steals) priority: 200 and 10. Here the
    // new voice has priority 1, so it cannot steal either.
    let low_priority = EventDefinition::new("SFX.Lowest", BusId::MASTER)
        .with_clip(ClipDefinition::new(Arc::clone(&arc)))
        .with_selection(SelectionMode::Single)
        .with_priority(1)
        .with_loop_mode(LoopMode::Loop);
    register_event(&control, low_priority);
    control.play_event("SFX.Lowest").unwrap();
    let _ = render(&mut renderer, 64);
    let stats = control.stats();
    assert_eq!(stats.active_voices, 2);
    assert_eq!(stats.rejected_plays, 1);
}

#[test]
fn pause_resume_and_fade_out() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Loop", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 10.0);
    register_event(&control, event);

    let handle = control.play_event("SFX.Loop").unwrap();
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 10) - 0.5).abs() < 1e-3);

    control.pause(handle).unwrap();
    let paused = render(&mut renderer, 64);
    assert!(paused.is_silent(1e-6));
    assert_eq!(control.stats().active_voices, 1);

    control.resume(handle).unwrap();
    let resumed = render(&mut renderer, 64);
    assert!((resumed.sample(0, 10) - 0.5).abs() < 1e-3);

    control.stop(handle).unwrap();
    // 10 ms fade at 48 kHz = 480 frames. First render applies the fade.
    let faded = render(&mut renderer, 512);
    assert!(faded.sample(0, 0) > 0.4);
    assert!(faded.sample(0, 479).abs() < 0.01);
    let stats = control.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.completed_voices, 1);
    let silent = render(&mut renderer, 64);
    assert!(silent.is_silent(1e-6));
}

#[test]
fn spatial_panning_attenuation_and_moving_emitter() {
    let (control, mut renderer) = create_engine(config(16)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let spatial = SpatialConfig {
        min_distance: 1.0,
        max_distance: 100.0,
        attenuation: AttenuationModel::None,
        gain: 1.0,
    };
    let event = EventDefinition::new("SFX.Spatial", BusId::MASTER)
        .with_clip(ClipDefinition::new(Arc::clone(&arc)))
        .with_selection(SelectionMode::Single)
        .with_spatial(spatial)
        .with_loop_mode(LoopMode::Loop);
    register_event(&control, event);

    control
        .play_event_with(
            "SFX.Spatial",
            PlayOptions::new().at_position([10.0, 0.0, 0.0]),
        )
        .unwrap();
    // Let spatial gain smoothing settle (5 ms).
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    assert!(out.channel(1)[10] > 0.45);
    assert!(out.channel(0)[10].abs() < 0.02);
    control.stop_all().unwrap();
    let _ = render(&mut renderer, 256);

    // Distance attenuation: linear at 50.5 of [1, 100] -> ~0.5 gain.
    let linear = SpatialConfig {
        min_distance: 1.0,
        max_distance: 100.0,
        attenuation: AttenuationModel::Linear,
        gain: 1.0,
    };
    let event2 = EventDefinition::new("SFX.Far", BusId::MASTER)
        .with_clip(ClipDefinition::new(Arc::clone(&arc)))
        .with_selection(SelectionMode::Single)
        .with_spatial(linear)
        .with_loop_mode(LoopMode::Loop);
    register_event(&control, event2);
    control
        .play_event_with("SFX.Far", PlayOptions::new().at_position([0.0, 0.0, -50.5]))
        .unwrap();
    let _ = render(&mut renderer, 512);
    let far = render(&mut renderer, 64);
    // 0.5 source * 0.5 linear attenuation * 0.7071 constant-power center pan.
    let expected = 0.5 * 0.5 * std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        (far.sample(0, 20) - expected).abs() < 0.02,
        "got {}, expected {expected}",
        far.sample(0, 20)
    );
    control.stop_all_with_fade(0.0).unwrap();
    let _ = render(&mut renderer, 64);

    // Moving emitter: right, then left.
    let emitter = control.create_emitter().unwrap();
    control.set_listener(Listener::default()).unwrap();
    control
        .set_emitter_position(emitter, [10.0, 0.0, 0.0])
        .unwrap();
    control
        .play_event_with("SFX.Spatial", PlayOptions::new().on_emitter(emitter))
        .unwrap();
    let _ = render(&mut renderer, 512);
    let right = render(&mut renderer, 64);
    assert!(right.channel(1)[10] > right.channel(0)[10]);

    control
        .set_emitter_position(emitter, [-10.0, 0.0, 0.0])
        .unwrap();
    let _ = render(&mut renderer, 512);
    let left = render(&mut renderer, 64);
    assert!(left.channel(0)[10] > left.channel(1)[10]);
}

#[test]
fn bus_effect_chain_processes_audio() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 4_800), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single);
    register_event(&control, event);

    control
        .add_bus_effect(BusId::MASTER, Box::new(kokoro_dsp::Gain::new(0.25)))
        .unwrap();
    control.play_event("SFX.DC").unwrap();
    let out = render(&mut renderer, 128);
    assert!(
        (out.sample(0, 64) - 0.249).abs() < 0.01,
        "got {}",
        out.sample(0, 64)
    );
}

#[test]
fn interleaved_and_planar_render_match() {
    let (control_a, mut renderer_a) = create_engine(config(8)).unwrap();
    let (control_b, mut renderer_b) = create_engine(config(8)).unwrap();
    for control in [&control_a, &control_b] {
        let asset = control
            .register_asset_buffer(
                Some("tone".into()),
                sine_buffer(330.0, 0.3, 48_000, 48_000),
                48_000,
            )
            .unwrap();
        let arc = control.asset(asset).unwrap();
        let event = EventDefinition::new("SFX.Tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(arc))
            .with_selection(SelectionMode::Single);
        register_event(control, event);
        control.play_event("SFX.Tone").unwrap();
    }

    let frames = 1_000;
    let planar = render(&mut renderer_a, frames);
    let mut interleaved = vec![0.0_f32; frames * 2];
    let written = renderer_b.render_interleaved(&mut interleaved);
    assert_eq!(written, frames);
    for frame in 0..frames {
        assert!((interleaved[frame * 2] - planar.sample(0, frame)).abs() < 1e-6);
        assert!((interleaved[frame * 2 + 1] - planar.sample(1, frame)).abs() < 1e-6);
    }
    assert_eq!(control_a.sample_position(), control_b.sample_position());
}

#[test]
fn renderer_splits_large_callbacks_deterministically() {
    let (control_a, mut renderer_a) = create_engine(config(8)).unwrap();
    let (control_b, mut renderer_b) = create_engine(config(8)).unwrap();
    for control in [&control_a, &control_b] {
        let asset = control
            .register_asset_buffer(
                Some("tone".into()),
                sine_buffer(500.0, 0.4, 48_000, 48_000),
                48_000,
            )
            .unwrap();
        let arc = control.asset(asset).unwrap();
        let event = EventDefinition::new("SFX.Tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(arc))
            .with_selection(SelectionMode::Single)
            .with_randomization(0.5, 2.0);
        register_event(control, event);
        control.play_event("SFX.Tone").unwrap();
    }
    let output_a = render(&mut renderer_a, 2_000);
    let mut output_b = Vec::new();
    let mut total = 0;
    while total < 2_000 {
        let frames = (2_000 - total).min(128);
        let block = render(&mut renderer_b, frames);
        output_b.extend_from_slice(block.channel(0));
        total += frames;
    }
    assert_eq!(renderer_a.audio_config(), renderer_b.audio_config());
    // Both renderers advanced by the same number of frames; the voice output
    // is deterministic because event randomization is seeded identically.
    assert_eq!(control_a.sample_position(), 2_000);
    assert_eq!(control_b.sample_position(), 2_000);
    assert_eq!(output_a.channel(0), output_b.as_slice());
}

#[test]
fn runtime_bus_effect_param_updates_output() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    control
        .add_bus_effect(BusId::MASTER, Box::new(kokoro_dsp::Gain::new(1.0)))
        .unwrap();
    control.play_event("SFX.DC").unwrap();

    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 1.0).abs() < 0.05);

    control
        .set_bus_effect_param(BusId::MASTER, "gain", "gain", 0.25)
        .unwrap();
    // Gain smoothing is 5 ms (240 frames at 48 kHz); let it settle.
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    assert!(
        (out.sample(0, 32) - 0.25).abs() < 0.01,
        "got {}",
        out.sample(0, 32)
    );

    // Unknown effects are reported before submission and leave audio unchanged.
    assert!(
        control
            .set_bus_effect_param(BusId::MASTER, "missing-effect", "gain", 0.0)
            .is_err()
    );
    let _ = render(&mut renderer, 64);
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.25).abs() < 0.01);
}

#[test]
fn runtime_effect_param_input_validation() {
    let (control, _renderer) = create_engine(config(4)).unwrap();
    control
        .add_bus_effect(BusId::MASTER, Box::new(kokoro_dsp::Gain::new(1.0)))
        .unwrap();
    assert!(matches!(
        control.set_bus_effect_param(BusId(99), "gain", "gain", 0.5),
        Err(EngineError::BusNotFound(_))
    ));
    assert!(matches!(
        control.set_bus_effect_param(BusId::MASTER, "gain", "gain", f32::NAN),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_bus_effect_param(BusId::MASTER, "", "gain", 0.5),
        Err(EngineError::InvalidValue(_))
    ));
    let long_name = "x".repeat(33);
    assert!(matches!(
        control.set_bus_effect_param(BusId::MASTER, &long_name, "gain", 0.5),
        Err(EngineError::InvalidValue(_))
    ));
    control
        .set_bus_effect_param(BusId::MASTER, "gain", "gain", 0.5)
        .unwrap();
    control
        .set_master_effect_param("gain", "gain", 0.75)
        .unwrap();
}

#[test]
fn new_effects_integrate_with_mixer() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    control
        .add_bus_effect(
            BusId::MASTER,
            Box::new(kokoro_dsp::Compressor::new(-12.0, 4.0, 5.0, 100.0)),
        )
        .unwrap();
    control
        .add_bus_effect(
            BusId::MASTER,
            Box::new(kokoro_dsp::Reverb::new(0.5, 0.5, 0.2)),
        )
        .unwrap();
    control
        .add_bus_effect(
            BusId::MASTER,
            Box::new(kokoro_dsp::Chorus::new(0.5, 2.0, 10.0, 0.3)),
        )
        .unwrap();
    control.play_event("SFX.DC").unwrap();
    let out = render(&mut renderer, 512);
    assert!(out.peak() > 0.01);
    assert!(out.samples().iter().all(|s| s.is_finite()));
}

#[test]
fn parameter_mappings_drive_gain_and_pan() {
    let (control, mut renderer) = create_engine(config(16)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Parameter", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0)
        .with_parameter_mapping(kokoro_engine::ParameterMapping::new(
            "Volume",
            kokoro_engine::VoiceParameterTarget::Gain,
            0.0,
            10.0,
            0.25,
            1.0,
        ))
        .with_parameter_mapping(kokoro_engine::ParameterMapping::new(
            "Pan",
            kokoro_engine::VoiceParameterTarget::Pan,
            0.0,
            1.0,
            0.0,
            1.0,
        ));
    register_event(&control, event);
    let handle = control.play_event("SFX.Parameter").unwrap();

    control.set_parameter("Volume", 0.).unwrap();
    // Explicit zero: gain 0.25, pan 0 -> both channels 0.25.
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.25).abs() < 0.01);
    assert!((out.sample(1, 32) - 0.25).abs() < 0.01);

    control.set_parameter("Volume", 10.0).unwrap();
    control.set_parameter("Pan", 1.0).unwrap();
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    assert!(out.sample(1, 32) > 0.95);
    assert!(out.sample(0, 32).abs() < 0.02);

    control.set_parameter("Volume", 5.0).unwrap();
    control.set_parameter("Pan", 0.0).unwrap();
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    let expected = 0.25 + 0.75 * 0.5;
    assert!((out.sample(0, 32) - expected).abs() < 0.02);
    assert!((out.sample(1, 32) - expected).abs() < 0.02);

    control.stop_immediately(handle).unwrap();
    let _ = render(&mut renderer, 64);
}

#[test]
fn parameter_pitch_binding_changes_playback_rate() {
    let (control, mut renderer) = create_engine(config(16)).unwrap();
    let asset = control
        .register_asset_buffer(None, sine_buffer(440.0, 0.4, 4_800, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Pitch", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0)
        .with_parameter_mapping(kokoro_engine::ParameterMapping::new(
            "Speed",
            kokoro_engine::VoiceParameterTarget::Pitch,
            0.0,
            1.0,
            1.0,
            2.0,
        ));
    register_event(&control, event);
    control.set_parameter("Speed", 1.0).unwrap();
    control.play_event("SFX.Pitch").unwrap();
    // At 2x pitch, 0.05s of output covers 0.1s of the 440 Hz source (44 cycles).
    let out = render(&mut renderer, 2_400);
    let crossings = zero_crossings(out.channel(0));
    assert!(
        (crossings as i32 - 88).abs() <= 2,
        "expected ~88 zero crossings at 2x pitch, got {crossings}"
    );
}

#[test]
fn inherited_and_global_selectors_select_clips() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let metal = control
        .register_asset_buffer(None, dc_buffer(0.25, 4_800), 48_000)
        .unwrap();
    let wood = control
        .register_asset_buffer(None, dc_buffer(0.75, 4_800), 48_000)
        .unwrap();
    let metal = control.asset(metal).unwrap();
    let wood = control.asset(wood).unwrap();
    let event = EventDefinition::new("SFX.Step", BusId::MASTER)
        .with_clip(ClipDefinition::new(metal).with_selector("Surface", "Metal"))
        .with_clip(ClipDefinition::new(wood).with_selector("Surface", "Wood"))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    register_event(&control, event);

    // No matching selector -> play is rejected.
    let _ = control.play_event("SFX.Step").unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.stats().rejected_plays, 1);
    assert_eq!(control.stats().active_voices, 0);

    control.set_selector("Surface", "Metal").unwrap();
    let handle = control.play_event("SFX.Step").unwrap();
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.25).abs() < 0.01);
    control.stop_immediately(handle).unwrap();
    let _ = render(&mut renderer, 16);

    control.set_selector("Surface", "Wood").unwrap();
    let handle = control.play_event("SFX.Step").unwrap();
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.75).abs() < 0.01);
    control.stop_immediately(handle).unwrap();
    let _ = render(&mut renderer, 16);

    // Global selector clips.
    let state_a = control
        .register_asset_buffer(None, dc_buffer(0.3, 4_800), 48_000)
        .unwrap();
    let state_b = control
        .register_asset_buffer(None, dc_buffer(0.9, 4_800), 48_000)
        .unwrap();
    let state_a = control.asset(state_a).unwrap();
    let state_b = control.asset(state_b).unwrap();
    let event = EventDefinition::new("SFX.GlobalSelector", BusId::MASTER)
        .with_clip(ClipDefinition::new(state_a).with_global_selector("Gameplay", "Idle"))
        .with_clip(ClipDefinition::new(state_b).with_global_selector("Gameplay", "Boss"))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    control.set_selector("Gameplay", "Boss").unwrap();
    let handle = control.play_event("SFX.GlobalSelector").unwrap();
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.9).abs() < 0.01);
    control.stop_immediately(handle).unwrap();
    let _ = render(&mut renderer, 16);

    control.set_selector("Gameplay", "Idle").unwrap();
    let handle = control.play_event("SFX.GlobalSelector").unwrap();
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 0.3).abs() < 0.01);
    control.stop_immediately(handle).unwrap();
    let _ = render(&mut renderer, 16);
}

#[test]
fn parameter_and_condition_validation() {
    let (control, _renderer) = create_engine(config(4)).unwrap();
    assert!(matches!(
        control.set_parameter("", 0.5),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_parameter("x", f32::NAN),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_selector("", "Metal"),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_selector("Gameplay", ""),
        Err(EngineError::InvalidValue(_))
    ));
    control.set_parameter("Speed", 1.5).unwrap();
    control.set_selector("Surface", "Metal").unwrap();
    control.set_selector("Gameplay", "Idle").unwrap();

    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 4_800), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let bad_parameter = EventDefinition::new("Bad.Parameter", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc.clone()))
        .with_parameter_mapping(kokoro_engine::ParameterMapping::new(
            "Speed",
            kokoro_engine::VoiceParameterTarget::Gain,
            1.0,
            1.0,
            0.0,
            1.0,
        ));
    assert!(matches!(
        control.register_event(bad_parameter),
        Err(EngineError::InvalidValue(_))
    ));
    let bad_selector = EventDefinition::new("Bad.Selector", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc.clone()).with_selector("", "Metal"));
    assert!(matches!(
        control.register_event(bad_selector),
        Err(EngineError::InvalidValue(_))
    ));
    let bad_state = EventDefinition::new("Bad.GlobalSelector", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc).with_global_selector("Gameplay", ""));
    assert!(matches!(
        control.register_event(bad_state),
        Err(EngineError::InvalidValue(_))
    ));
}

#[test]
fn bus_send_routes_to_return_bus() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let reverb = control.create_bus("Reverb", None).unwrap();
    let sfx = control.create_bus("SFX", None).unwrap();
    control.set_bus_volume(sfx, 0.5).unwrap();
    control.set_bus_send(sfx, reverb, 0.5).unwrap();

    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", sfx)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);

    // Warm up bus volume smoothing.
    let _ = render(&mut renderer, 512);
    control.play_event("SFX.DC").unwrap();
    let out = render(&mut renderer, 64);
    // SFX post-fader = 0.5; direct master 0.5 + send 0.5 * 0.5 = 0.75.
    assert!(
        (out.sample(0, 32) - 0.75).abs() < 0.01,
        "got {}",
        out.sample(0, 32)
    );

    assert!(matches!(
        control.set_bus_send(BusId::MASTER, sfx, 0.5),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_bus_send(reverb, sfx, 0.5),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_bus_send(sfx, sfx, 0.5),
        Err(EngineError::InvalidValue(_))
    ));
    assert!(matches!(
        control.set_bus_send(sfx, reverb, f32::NAN),
        Err(EngineError::InvalidValue(_))
    ));
}

#[test]
fn snapshots_restore_bus_and_send_state() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let reverb = control.create_bus("Reverb", None).unwrap();
    let sfx = control.create_bus("SFX", None).unwrap();
    control.set_bus_volume(sfx, 1.0).unwrap();
    control.set_bus_send(sfx, reverb, 0.5).unwrap();
    control.save_snapshot("Loud").unwrap();

    control.set_bus_volume(sfx, 0.25).unwrap();
    control.set_bus_send(sfx, reverb, 0.0).unwrap();
    control.set_bus_mute(sfx, true).unwrap();
    control.save_snapshot("Quiet").unwrap();

    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", sfx)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    control.play_event("SFX.DC").unwrap();

    control.apply_snapshot("Loud").unwrap();
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    // 1.0 direct + 0.5 send to Reverb.
    assert!(
        (out.sample(0, 32) - 1.5).abs() < 0.02,
        "loud snapshot output {}",
        out.sample(0, 32)
    );

    control.apply_snapshot("Quiet").unwrap();
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    assert!(out.is_silent(1e-4));

    control.apply_snapshot("Loud").unwrap();
    let _ = render(&mut renderer, 512);
    let out = render(&mut renderer, 64);
    assert!((out.sample(0, 32) - 1.5).abs() < 0.02);

    assert!(matches!(
        control.apply_snapshot("Missing"),
        Err(EngineError::SnapshotNotFound(_))
    ));
    assert!(control.snapshot("Quiet").is_some());
    assert!(control.remove_snapshot("Quiet"));
    assert!(!control.remove_snapshot("Quiet"));
}

#[test]
fn sequential_and_shuffle_clip_selection() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let mut assets = Vec::new();
    for value in [0.25_f32, 0.5, 0.75] {
        let id = control
            .register_asset_buffer(None, dc_buffer(value, 4_800), 48_000)
            .unwrap();
        assets.push(control.asset(id).unwrap());
    }
    let sequential = EventDefinition::new("SFX.Sequential", BusId::MASTER)
        .with_clip(ClipDefinition::new(assets[0].clone()))
        .with_clip(ClipDefinition::new(assets[1].clone()))
        .with_clip(ClipDefinition::new(assets[2].clone()))
        .with_selection(SelectionMode::Sequential)
        .with_fades(0.0, 0.0);
    register_event(&control, sequential);

    let mut values = Vec::new();
    for _ in 0..4 {
        let handle = control.play_event("SFX.Sequential").unwrap();
        let out = render(&mut renderer, 32);
        values.push((out.sample(0, 10) * 4.0).round() / 4.0);
        control.stop_immediately(handle).unwrap();
        let _ = render(&mut renderer, 16);
    }
    assert_eq!(values, vec![0.25, 0.5, 0.75, 0.25]);

    let shuffle = EventDefinition::new("SFX.Shuffle", BusId::MASTER)
        .with_clip(ClipDefinition::new(assets[0].clone()))
        .with_clip(ClipDefinition::new(assets[1].clone()))
        .with_clip(ClipDefinition::new(assets[2].clone()))
        .with_selection(SelectionMode::Shuffle)
        .with_fades(0.0, 0.0);
    register_event(&control, shuffle);
    let mut shuffled = Vec::new();
    for _ in 0..3 {
        let handle = control.play_event("SFX.Shuffle").unwrap();
        let out = render(&mut renderer, 32);
        shuffled.push(out.sample(0, 10));
        control.stop_immediately(handle).unwrap();
        let _ = render(&mut renderer, 16);
    }
    shuffled.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(shuffled.len(), 3);
    assert!((shuffled[0] - 0.25).abs() < 0.01);
    assert!((shuffled[1] - 0.5).abs() < 0.01);
    assert!((shuffled[2] - 0.75).abs() < 0.01);
}

#[test]
fn event_cooldown_rejects_rapid_replays() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 4_800), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Cooldown", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0)
        .with_cooldown_ms(100.0);
    register_event(&control, event);

    let _ = control.play_event("SFX.Cooldown").unwrap();
    let _ = render(&mut renderer, 64);
    let _ = control.play_event("SFX.Cooldown").unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.stats().rejected_plays, 1);

    // 100 ms = 4800 frames; after enough frames the cooldown expires.
    let _ = render(&mut renderer, 4_800);
    let _ = control.play_event("SFX.Cooldown").unwrap();
    let _ = render(&mut renderer, 64);
    let stats = control.stats();
    assert_eq!(stats.rejected_plays, 1);
    assert_eq!(stats.total_plays, 2);
    assert_eq!(stats.active_voices, 2);
}

#[test]
fn clip_loop_region_wraps_at_loop_end() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let data: Vec<f32> = (0..8).map(|i| (i as f32 + 1.0) * 0.1).collect();
    let asset = control
        .register_asset_buffer(
            Some("ramp".into()),
            AudioBuffer::from_planar(1, 8, data),
            48_000,
        )
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.LoopRegion", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc).with_loop_region(2, Some(5)))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    control.play_event("SFX.LoopRegion").unwrap();
    let out = render(&mut renderer, 12);
    let expected = [0.1, 0.2, 0.3, 0.4, 0.5, 0.3, 0.4, 0.5, 0.3, 0.4, 0.5, 0.3];
    for (frame, expected) in expected.iter().enumerate() {
        let actual = out.sample(0, frame);
        assert!(
            (actual - expected).abs() < 1e-4,
            "frame {frame}: expected {expected}, got {actual}"
        );
    }

    // Validate invalid loop regions at registration.
    let arc = control.asset(control.asset_id("ramp").unwrap()).unwrap();
    let invalid = EventDefinition::new("SFX.BadLoop", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc).with_loop_region(5, Some(5)))
        .with_selection(SelectionMode::Single);
    assert!(matches!(
        control.register_event(invalid),
        Err(EngineError::InvalidValue(_))
    ));
}

#[test]
fn sample_accurate_schedule_starts_at_exact_frame() {
    let (control, mut renderer) = create_engine(config(8)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Scheduled", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    register_event(&control, event);

    let _handle = control.schedule_event("SFX.Scheduled", 100).unwrap();
    let first = render(&mut renderer, 64);
    assert!(first.is_silent(1e-6), "voice started before schedule");
    assert_eq!(control.stats().active_voices, 1);
    assert_eq!(control.sample_position(), 64);

    let second = render(&mut renderer, 128);
    assert!(second.sample(0, 35).abs() < 1e-6);
    assert!((second.sample(0, 36) - 0.5).abs() < 0.01);
    assert!((second.sample(0, 99) - 0.5).abs() < 0.01);
    assert_eq!(control.sample_position(), 192);
}

#[test]
fn voice_effects_process_and_clear_on_voice_reuse() {
    let (control, mut renderer) = create_engine(config(4)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);

    let first = control.play_event("SFX.DC").unwrap();
    control
        .add_voice_effect(first, Box::new(kokoro_dsp::Gain::new(0.25)))
        .unwrap();
    let out = render(&mut renderer, 64);
    assert!(
        (out.sample(0, 32) - 0.25).abs() < 0.01,
        "voice effect not applied: {}",
        out.sample(0, 32)
    );
    control.stop_immediately(first).unwrap();
    let _ = render(&mut renderer, 16);

    // Reusing the slot must not inherit the previous voice's effect chain.
    let _second = control.play_event("SFX.DC").unwrap();
    let out = render(&mut renderer, 64);
    assert!(
        (out.sample(0, 32) - 1.0).abs() < 0.02,
        "voice effect leaked into reused slot: {}",
        out.sample(0, 32)
    );

    // Unknown handles simply discard the effect safely.
    control
        .add_voice_effect(VoiceHandle(99_999), Box::new(kokoro_dsp::Gain::new(0.1)))
        .unwrap();
    let _ = render(&mut renderer, 16);
    assert_eq!(control.stats().dropped_commands, 0);
}

#[test]
fn snapshot_restores_bus_effect_params() {
    let (control, mut renderer) = create_engine(config(4)).unwrap();
    control
        .add_bus_effect(BusId::MASTER, Box::new(kokoro_dsp::Gain::new(0.25)))
        .unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(1.0, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.DC", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    control
        .set_master_effect_param("gain", "gain", 0.25)
        .unwrap();
    control.save_snapshot("FX").unwrap();
    let snapshot = control.snapshot("FX").unwrap();
    assert!(snapshot.effect_params.iter().any(|entry| {
        entry.bus == BusId::MASTER
            && entry.effect == "gain"
            && entry.param == "gain"
            && (entry.value - 0.25).abs() < 1e-6
    }));

    control.play_event("SFX.DC").unwrap();
    let out = render(&mut renderer, 512);
    assert!((out.sample(0, 500) - 0.25).abs() < 0.02);

    control
        .set_master_effect_param("gain", "gain", 1.0)
        .unwrap();
    let out = render(&mut renderer, 512);
    assert!((out.sample(0, 500) - 1.0).abs() < 0.02);

    control.apply_snapshot("FX").unwrap();
    let out = render(&mut renderer, 512);
    assert!(
        (out.sample(0, 500) - 0.25).abs() < 0.02,
        "snapshot did not restore effect param: {}",
        out.sample(0, 500)
    );
}

#[test]
fn voice_effect_tail_keeps_voice_alive_after_source_end() {
    let (control, mut renderer) = create_engine(config(4)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Tail", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    register_event(&control, event);
    let handle = control.play_event("SFX.Tail").unwrap();
    control
        .add_voice_effect(
            handle,
            Box::new(kokoro_dsp::Delay::with_max_delay(10.0, 0.25, 1.0, 10.0)),
        )
        .unwrap();
    let mut out = render(&mut renderer, 64);
    assert_eq!(control.stats().active_voices, 1);
    for _ in 0..200 {
        renderer.render_planar(&mut out);
        control.maintain();
        if control.stats().active_voices == 0 {
            break;
        }
    }
    let stats = control.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.completed_voices, 1);
    assert_eq!(stats.dropped_commands, 0);
}

#[test]
fn schedule_after_and_quantized_helpers() {
    let (control, mut renderer) = create_engine(config(4)).unwrap();
    let asset = control
        .register_asset_buffer(None, dc_buffer(0.5, 48_000), 48_000)
        .unwrap();
    let arc = control.asset(asset).unwrap();
    let event = EventDefinition::new("SFX.Grid", BusId::MASTER)
        .with_clip(ClipDefinition::new(arc))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0);
    register_event(&control, event);

    // Current sample position is 0; the next 64-frame grid boundary is 64.
    let _ = control.schedule_event_quantized("SFX.Grid", 64).unwrap();
    let first = render(&mut renderer, 64);
    assert!(first.is_silent(1e-6));
    let second = render(&mut renderer, 64);
    assert!((second.sample(0, 0) - 0.5).abs() < 0.01);

    let handle = control.schedule_event_after("SFX.Grid", 0.01).unwrap();
    assert!(handle.raw() > 0);
    let _ = render(&mut renderer, 64);
}
