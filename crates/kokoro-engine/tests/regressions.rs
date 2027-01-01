use kokoro_dsp::{Delay, Gain};
use kokoro_engine::*;
use kokoro_spatial::{Listener, SpatialConfig};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn config() -> EngineConfig {
    EngineConfig::new(AudioConfig {
        sample_rate: 48_000,
        channels: 1,
        max_block_size: 256,
    })
}
fn event(control: &EngineControl, name: &str, samples: Vec<f32>) -> EventDefinition {
    let id = control
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, samples.len(), samples),
            48_000,
        )
        .unwrap();
    EventDefinition::new(name, BusId::MASTER)
        .with_clip(ClipDefinition::new(control.asset(id).unwrap()))
        .with_selection(SelectionMode::Single)
        .with_fades(0.0, 0.0)
}
fn render(renderer: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut samples = vec![0.0; frames];
    renderer.render_interleaved(&mut samples);
    samples
}

#[test]
fn rejecting_an_ineligible_play_preserves_existing_voice() {
    let (control, mut renderer) = create_engine(config().with_max_voices(1)).unwrap();
    control
        .register_event(event(&control, "existing", vec![0.5; 1024]).with_loop_mode(LoopMode::Loop))
        .unwrap();
    let mut ineligible = event(&control, "ineligible", vec![1.0; 1024]);
    ineligible.clips[0] = ineligible.clips[0]
        .clone()
        .with_selector("surface", "metal");
    control.register_event(ineligible).unwrap();
    control.play_event("existing").unwrap();
    render(&mut renderer, 32);
    let rejected = control.play_event("ineligible").unwrap();
    assert!(
        render(&mut renderer, 32)
            .iter()
            .all(|sample| *sample == 0.5)
    );
    assert_eq!(control.stats().stolen_voices, 0);
    assert_eq!(control.stats().rejected_plays, 1);
    assert!(
        std::iter::from_fn(|| control.poll_voice_event())
            .any(|event| event.handle == rejected && event.kind == VoiceEventKind::Rejected)
    );
}

#[test]
fn emitter_slots_are_reusable_and_stale_ids_are_rejected() {
    let mut cfg = config();
    cfg.max_emitters = 1;
    let (control, mut renderer) = create_engine(cfg).unwrap();
    let first = control.create_emitter().unwrap();
    control
        .set_emitter_position(first, [1.0, 0.0, 0.0])
        .unwrap();
    control.destroy_emitter(first).unwrap();
    let second = control.create_emitter().unwrap();
    assert_ne!(first, second);
    assert!(control.set_emitter_position(first, [0.0; 3]).is_err());
    control
        .set_emitter_position(second, [2.0, 0.0, 0.0])
        .unwrap();
    render(&mut renderer, 32);
    control.destroy_emitter(second).unwrap();
    assert!(control.create_emitter().is_ok());
}

#[test]
fn stateful_event_budget_recovers_after_unregister() {
    let mut cfg = config();
    cfg.max_event_states = 1;
    let (control, mut renderer) = create_engine(cfg).unwrap();
    for _ in 0..8 {
        control
            .register_event(event(&control, "cooldown", vec![0.25; 8]).with_cooldown_ms(100.0))
            .unwrap();
        control.play_event("cooldown").unwrap();
        control.play_event("cooldown").unwrap();
        render(&mut renderer, 16);
        assert!(control.unregister_event("cooldown"));
        control.maintain();
    }
    assert_eq!(control.stats().rejected_plays, 8);
}

#[test]
fn delay_tail_preserves_last_frame_impulse_across_block_sizes() {
    let run = |chunk: usize| {
        let (control, mut renderer) = create_engine(config()).unwrap();
        let mut input = vec![0.0; 256];
        input[255] = 1.0;
        control
            .register_event(event(&control, "impulse", input))
            .unwrap();
        let handle = control.play_event("impulse").unwrap();
        control
            .add_voice_effect(handle, Box::new(Delay::with_max_delay(1.0, 0.0, 1.0, 1.0)))
            .unwrap();
        let mut output = Vec::new();
        while output.len() < 512 {
            output.extend(render(&mut renderer, chunk.min(512 - output.len())));
        }
        assert_eq!(control.stats().active_voices, 0);
        output
    };
    let output = run(256);
    assert_eq!(output[303], 1.0);
    assert_eq!(output.iter().filter(|sample| **sample != 0.0).count(), 1);
    assert_eq!(output, run(31));
}

#[test]
fn distant_spatial_voice_is_silent_from_first_sample() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    control
        .register_event(
            event(&control, "far", vec![1.0; 1024]).with_spatial(SpatialConfig::default()),
        )
        .unwrap();
    control
        .play_event_with("far", PlayOptions::new().at_position([1000.0, 0.0, 0.0]))
        .unwrap();
    assert!(
        render(&mut renderer, 512)
            .iter()
            .all(|sample| *sample == 0.0)
    );
    assert!(
        control
            .set_listener(Listener::at([f32::NAN, 0.0, 0.0]))
            .is_err()
    );
}

#[test]
fn parameter_ramp_is_sample_identical_for_different_callback_sizes() {
    let run = |chunk: usize| {
        let (control, mut renderer) = create_engine(config()).unwrap();
        control
            .register_event(
                event(&control, "parameter", vec![1.0; 4096]).with_parameter_mapping(
                    ParameterMapping::new("volume", VoiceParameterTarget::Gain, 0.0, 1.0, 0.0, 1.0),
                ),
            )
            .unwrap();
        control.play_event("parameter").unwrap();
        render(&mut renderer, 1);
        control.set_parameter("volume", 1.0).unwrap();
        let mut output = Vec::new();
        while output.len() < 512 {
            output.extend(render(&mut renderer, chunk.min(512 - output.len())));
        }
        output
    };
    let output = run(256);
    assert_eq!(output, run(64));
    assert_eq!(output, run(7));
    assert_eq!(output[239], 1.0);
}

#[test]
fn snapshot_is_one_atomic_command_even_with_capacity_one() {
    let mut cfg = config();
    cfg.max_commands = 1;
    let (control, mut renderer) = create_engine(cfg).unwrap();
    control.set_master_volume(0.25).unwrap();
    render(&mut renderer, 256);
    control.save_snapshot("quiet").unwrap();
    control.set_master_volume(1.0).unwrap();
    render(&mut renderer, 256);
    control.apply_snapshot("quiet").unwrap();
    // A failed second transaction must not change the accepted mirror.
    assert!(matches!(
        control.set_master_volume(0.5),
        Err(EngineError::CommandQueueFull)
    ));
    control.save_snapshot("mirror").unwrap();
    assert_eq!(control.snapshot("mirror").unwrap().buses[0].volume, 0.25);
    render(&mut renderer, 256);
    control
        .register_event(event(&control, "dc", vec![1.0; 512]))
        .unwrap();
    control.play_event("dc").unwrap();
    assert!(
        render(&mut renderer, 32)
            .iter()
            .all(|sample| *sample == 0.25)
    );
}

#[test]
fn capacity_failures_are_reported_and_snapshot_releases_sends() {
    let mut cfg = config();
    cfg.max_sends_per_bus = 1;
    cfg.max_effects_per_bus = 1;
    cfg.max_parameters = 1;
    cfg.max_selectors = 1;
    let (control, mut renderer) = create_engine(cfg).unwrap();
    let a = control.create_bus("a", None).unwrap();
    let b = control.create_bus("b", None).unwrap();
    let source = control.create_bus("source", None).unwrap();
    control.save_snapshot("empty").unwrap();
    control.set_bus_send(source, a, 1.0).unwrap();
    assert!(matches!(
        control.set_bus_send(source, b, 1.0),
        Err(EngineError::CapacityExceeded(_))
    ));
    control.apply_snapshot("empty").unwrap();
    control.set_bus_send(source, b, 1.0).unwrap();
    control
        .add_bus_effect(source, Box::new(Gain::new(1.0)))
        .unwrap();
    assert!(
        control
            .add_bus_effect(source, Box::new(Gain::new(1.0)))
            .is_err()
    );
    control.set_parameter("a", 1.0).unwrap();
    assert!(control.set_parameter("b", 1.0).is_err());
    control.set_selector("a", "x").unwrap();
    assert!(control.set_selector("b", "x").is_err());
    control.set_selector("a", "y").unwrap();
    control.clear_selector("a").unwrap();
    control.set_selector("b", "x").unwrap();
    let mut definition = event(&control, "dc", vec![0.25; 512]);
    definition.bus = source;
    control.register_event(definition).unwrap();
    control.play_event("dc").unwrap();
    assert_eq!(render(&mut renderer, 32)[0], 0.5);
}

#[test]
fn loop_interpolation_wraps_to_loop_start() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    let mut definition = event(&control, "loop", vec![0.0, 1.0, 9.0]);
    definition.loop_mode = LoopMode::Loop;
    definition.clips[0] = definition.clips[0].clone().with_loop_region(0, Some(2));
    control.register_event(definition).unwrap();
    control
        .play_event_with("loop", PlayOptions::new().with_pitch(0.5))
        .unwrap();
    assert_eq!(
        render(&mut renderer, 8),
        vec![0.0, 0.5, 1.0, 0.5, 0.0, 0.5, 1.0, 0.5]
    );
}

#[test]
fn stopping_a_scheduled_voice_cancels_it_without_future_audio() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    control
        .register_event(event(&control, "future", vec![1.0; 512]).with_fades(0.0, 5.0))
        .unwrap();
    let handle = control.schedule_event("future", 1000).unwrap();
    control.stop(handle).unwrap();
    assert!(
        render(&mut renderer, 2048)
            .iter()
            .all(|sample| *sample == 0.0)
    );
    assert_eq!(control.stats().active_voices, 0);
}

#[test]
fn event_replacement_preserves_playing_definition() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    control
        .register_event(event(&control, "replace", vec![0.25; 512]))
        .unwrap();
    control.play_event("replace").unwrap();
    render(&mut renderer, 1);
    control
        .replace_event(event(&control, "replace", vec![0.5; 512]))
        .unwrap();
    control.play_event("replace").unwrap();
    assert_eq!(render(&mut renderer, 1), vec![0.75]);
}

#[test]
fn independent_effect_instances_and_closed_renderer() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    control
        .add_bus_effect(BusId::MASTER, Box::new(Gain::new(1.0)))
        .unwrap();
    control
        .add_bus_effect(BusId::MASTER, Box::new(Gain::new(1.0)))
        .unwrap();
    control
        .set_master_effect_param("gain", "gain", 0.5)
        .unwrap();
    render(&mut renderer, 256);
    control
        .register_event(event(&control, "dc", vec![1.0; 2048]))
        .unwrap();
    control.play_event("dc").unwrap();
    assert_eq!(render(&mut renderer, 1)[0], 0.5);
    control
        .set_bus_effect_param_at(BusId::MASTER, 1, "gain", 0.25)
        .unwrap();
    assert!((render(&mut renderer, 256)[255] - 0.125).abs() < 1e-6);
    drop(renderer);
    assert!(matches!(
        control.set_master_volume(1.0),
        Err(EngineError::Closed)
    ));
}

#[test]
fn snapshot_tracks_effect_instances_and_constructor_defaults() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    let first = control
        .add_bus_effect_with_id(BusId::MASTER, Box::new(Gain::new(0.5)))
        .unwrap();
    let second = control
        .add_bus_effect_with_id(BusId::MASTER, Box::new(Gain::new(0.25)))
        .unwrap();
    control.save_snapshot("initial").unwrap();
    control
        .set_master_effect_param("gain", "gain", 1.0)
        .unwrap();
    control
        .set_bus_effect_param_at(BusId::MASTER, first, "gain", 0.75)
        .unwrap();
    control
        .set_bus_effect_param_at(BusId::MASTER, second, "gain", 1.0)
        .unwrap();
    control.apply_snapshot("initial").unwrap();
    control
        .register_event(event(&control, "dc", vec![1.0; 1024]))
        .unwrap();
    control.play_event("dc").unwrap();
    assert!((render(&mut renderer, 512)[511] - 0.125).abs() < 1e-6);
    // A snapshot only restores recorded parameters. Appended effects stay live.
    let added = control
        .add_bus_effect_with_id(BusId::MASTER, Box::new(Gain::new(1.)))
        .unwrap();
    control
        .set_bus_effect_param_at(BusId::MASTER, added, "gain", 0.5)
        .unwrap();
    control.apply_snapshot("initial").unwrap();
    assert!((render(&mut renderer, 512)[511] - 0.0625).abs() < 1e-6);
    control.save_snapshot("current").unwrap();
    assert!(
        control
            .snapshot("current")
            .unwrap()
            .effect_params
            .iter()
            .any(|p| p.index == added && p.value == 0.5)
    );
}

#[test]
fn scheduled_cooldowns_are_checked_against_all_pending_starts() {
    let (control, mut renderer) = create_engine(config()).unwrap();
    control
        .register_event(event(&control, "cooldown", vec![1.0; 1]).with_cooldown_ms(1.0))
        .unwrap();
    control.schedule_event("cooldown", 1000).unwrap();
    control.schedule_event("cooldown", 100).unwrap();
    control.schedule_event("cooldown", 1001).unwrap();
    let pcm = render(&mut renderer, 1100);
    assert_eq!(pcm[100], 1.0);
    assert_eq!(pcm[1000], 1.0);
    assert_eq!(pcm[1001], 0.0);
    assert_eq!(control.stats().rejected_plays, 1);
}

#[test]
fn empty_source_cannot_steal() {
    let (c, mut r) = create_engine(config().with_max_voices(1)).unwrap();
    c.register_event(event(&c, "live", vec![0.5; 128])).unwrap();
    c.register_event(event(&c, "empty", vec![])).unwrap();
    c.play_event("live").unwrap();
    render(&mut r, 1);
    c.play_event("empty").unwrap();
    assert_eq!(render(&mut r, 1), [0.5]);
    assert_eq!((c.stats().stolen_voices, c.stats().rejected_plays), (0, 1));
}

#[test]
fn stop_at_exact_scheduled_block_boundary_is_silent() {
    let (c, mut r) = create_engine(config()).unwrap();
    c.register_event(event(&c, "scheduled", vec![1.0; 64]).with_fades(0.0, 5.0))
        .unwrap();
    let handle = c.schedule_event("scheduled", 64).unwrap();
    render(&mut r, 64);
    c.stop(handle).unwrap();
    assert_eq!(render(&mut r, 64), [0.0; 64]);
}

#[test]
fn replace_preserves_concurrency_and_cooldown() {
    for cooldown in [false, true] {
        let (c, mut r) = create_engine(config()).unwrap();
        let make = || {
            let e = event(&c, "music", vec![0.5; 4096]);
            if cooldown {
                e.with_cooldown_ms(100.0)
            } else {
                e.with_concurrency(1, ConcurrencyMode::Reject)
            }
        };
        let id = c.register_event(make()).unwrap();
        c.play_event("music").unwrap();
        render(&mut r, 8);
        assert_eq!(c.replace_event(make()).unwrap(), id);
        c.play_event("music").unwrap();
        assert_eq!(render(&mut r, 8), [0.5; 8]);
        assert_eq!(c.stats().rejected_plays, 1);
    }
}

#[test]
fn unpositioned_emitter_detaches_at_listener_pose() {
    let (c, mut r) = create_engine(config()).unwrap();
    let emitter = c.create_emitter().unwrap();
    c.register_event(event(&c, "attached", vec![1.0; 1024]))
        .unwrap();
    c.play_event_with("attached", PlayOptions::new().on_emitter(emitter))
        .unwrap();
    render(&mut r, 1);
    c.destroy_emitter(emitter).unwrap();
    c.set_listener(Listener::at([500.0, 0.0, 0.0])).unwrap();
    assert_eq!(render(&mut r, 256)[255], 0.0);
}

#[test]
fn voice_biquad_rings_after_last_source_sample() {
    let (c, mut r) = create_engine(config()).unwrap();
    c.register_event(event(&c, "impulse", vec![1.0])).unwrap();
    let handle = c.play_event("impulse").unwrap();
    c.add_voice_effect(
        handle,
        Box::new(kokoro_dsp::Biquad::low_pass(1000.0, 0.707)),
    )
    .unwrap();
    let pcm = render(&mut r, 1024);
    assert!(pcm[1].abs() > 0.001);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn effects_added_while_draining_get_their_full_tail() {
    let (c, mut r) = create_engine(config()).unwrap();
    c.register_event(event(&c, "impulse", vec![1.0])).unwrap();
    let handle = c.play_event("impulse").unwrap();
    let add = || {
        c.add_voice_effect(handle, Box::new(Delay::new(1.0, 0.0, 1.0)))
            .unwrap()
    };
    add();
    render(&mut r, 1);
    add();
    assert_eq!(render(&mut r, 96)[95], 1.0);
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn biquad_snapshot_restores_the_same_impulse_response() {
    let run = |restore| {
        let (c, mut r) = create_engine(config()).unwrap();
        c.add_bus_effect(
            BusId::MASTER,
            Box::new(kokoro_dsp::Biquad::low_pass(10.0, 0.707)),
        )
        .unwrap();
        c.save_snapshot("s").unwrap();
        if restore {
            c.apply_snapshot("s").unwrap();
        }
        c.register_event(event(&c, "impulse", vec![1.0])).unwrap();
        c.play_event("impulse").unwrap();
        render(&mut r, 32)
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn bus_limit_returns_capacity_error() {
    let (c, _r) = create_engine(config().with_max_buses(1)).unwrap();
    assert!(matches!(
        c.create_bus("extra", None),
        Err(EngineError::CapacityExceeded(_))
    ));
}

#[test]
fn contiguous_pcm_matches_scalar_at_scheduled_start_loop_and_volume_changes() {
    let run = |force_scalar| {
        let (c, mut r) = create_engine(config()).unwrap();
        let mut e = event(&c, "loop", (0..180).map(|n| n as f32 * 0.005).collect());
        e.clips[0] = e.clips[0].clone().with_loop_region(17, Some(151));
        c.register_event(e.with_loop_mode(LoopMode::Loop).with_volume(0.75))
            .unwrap();
        let h = c.schedule_event("loop", 15).unwrap();
        if force_scalar {
            c.add_voice_effect(h, Box::new(Gain::new(1.0))).unwrap();
        }
        let mut output = Vec::new();
        for block in 0..24 {
            if block == 4 {
                c.set_voice_volume(h, 0.5).unwrap();
            }
            if block == 18 {
                c.set_voice_pitch(h, 0.5).unwrap();
            }
            output.extend(render(&mut r, 39));
        }
        output
    };
    assert_eq!(run(false), run(true));
}
