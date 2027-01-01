use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

const SR: u32 = 48_000;

fn audio(max_block_size: usize) -> AudioConfig {
    AudioConfig {
        sample_rate: SR,
        channels: 1,
        max_block_size,
    }
}

fn managed(
    real: usize,
    max_block_size: usize,
    management: VoiceManagementConfig,
) -> (EngineControl, EngineRenderer) {
    create_engine_with_voice_management(
        EngineConfig::new(audio(max_block_size)).with_max_voices(real),
        management,
    )
    .unwrap()
}

fn render(renderer: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut samples = vec![0.0; frames];
    renderer.render_interleaved(&mut samples);
    samples
}

fn fade_ms(frames: usize) -> f32 {
    frames as f32 * 1000.0 / SR as f32
}

fn add_loop(control: &EngineControl, name: &str, value: f32, priority: u8) {
    let asset = control
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![value; 32]), SR)
        .unwrap();
    control
        .register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_fades(0.0, 0.0)
                .with_priority(priority),
        )
        .unwrap();
}

fn poll_events(control: &EngineControl) -> Vec<VoiceEvent> {
    std::iter::from_fn(|| control.poll_voice_event()).collect()
}

#[test]
fn pitched_pcm_loop_never_filters_the_intro_into_later_iterations() {
    let (c, mut r) = create_engine(EngineConfig::new(audio(64))).unwrap();
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(
                1,
                256,
                [vec![1.; 100], vec![0.; 100], vec![1.; 56]].concat(),
            ),
            SR,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("loop", BusId::MASTER)
            .with_loop_mode(LoopMode::Loop)
            .with_pitch(2.)
            .with_clip(
                ClipDefinition::new(c.asset(asset).unwrap()).with_loop_region(100, Some(200)),
            ),
    )
    .unwrap();
    c.play_event("loop").unwrap();
    let pcm = render(&mut r, 256);
    assert!(pcm[100..].iter().all(|&s| s == 0.));
}

#[test]
fn parameter_mute_crosses_threshold_after_the_audible_ramp() {
    for block in [1, 64, 257] {
        for mode in [LoopMode::Once, LoopMode::Loop] {
            let (c, mut r) = managed(1, block, VoiceManagementConfig::new(2));
            let id = c
                .register_asset_buffer(
                    None,
                    AudioBuffer::from_planar(1, 1024, vec![0.25; 1024]),
                    SR,
                )
                .unwrap();
            c.register_event(
                EventDefinition::new("tone", BusId::MASTER)
                    .with_loop_mode(mode)
                    .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                    .with_parameter_mapping(ParameterMapping::new(
                        "volume",
                        VoiceParameterTarget::Gain,
                        0.,
                        1.,
                        0.,
                        1.,
                    )),
            )
            .unwrap();
            c.set_parameter("volume", 1.).unwrap();
            c.play_event("tone").unwrap();
            render(&mut r, 256);
            c.set_parameter("volume", 0.).unwrap();
            let out = render(&mut r, 256);
            assert!(
                (out[119] - 0.125).abs() < 1e-5,
                "block {block}: {}",
                out[119]
            );
            assert!(out[239..].iter().all(|&s| s == 0.));
            let ev = poll_events(&c);
            assert_eq!(
                ev[1].kind,
                if mode == LoopMode::Once {
                    VoiceEventKind::Finished
                } else {
                    VoiceEventKind::Virtualized
                }
            );
            assert_eq!(ev[1].sample_position, 496);
        }
    }
}

#[test]
fn route_fades_hand_off_on_the_same_frame_for_all_callback_sizes() {
    for mode in ["bus", "user", "mix", "send"] {
        for step in [1, 64, 257, 512] {
            let mut policy = VoiceManagementConfig::new(2);
            policy.realize_fade_ms = 0.;
            let (c, mut r) = managed(1, step, policy);
            let parent = c.create_bus("parent", None).unwrap();
            let bus = c.create_bus("sfx", Some(parent)).unwrap();
            if mode == "send" {
                c.set_bus_mute(parent, true).unwrap();
                c.set_bus_send(bus, BusId::MASTER, 1.).unwrap();
            }
            add_loop(&c, "high", 0.25, 200);
            add_loop(&c, "low", 0.75, 10);
            c.play_event_with("high", PlayOptions::new().on_bus(bus))
                .unwrap();
            let low = c.play_event("low").unwrap();
            render(&mut r, 64);
            match mode {
                "bus" => c.set_bus_volume(bus, 0.).unwrap(),
                "user" => c.set_user_volume(bus, 0.).unwrap(),
                "mix" => {
                    c.push_mix_layer(&[(bus, -120.)], 5.).unwrap();
                }
                _ => c.set_bus_send(bus, BusId::MASTER, 0.).unwrap(),
            }
            let out = render(&mut r, 600);
            assert_eq!(
                out.iter().position(|&v| v > 0.5),
                Some(240),
                "{mode} step={step}"
            );
            assert!(poll_events(&c).iter().any(|e| e.handle == low
                && e.kind == VoiceEventKind::Realized
                && e.sample_position == 304));
        }
    }
}

#[test]
fn short_virtual_challenger_ending_during_a_handoff_releases_the_owner() {
    let mut m = VoiceManagementConfig::new(2);
    m.virtualize_fade_ms = 1.;
    m.realize_fade_ms = 0.;
    let (c, mut r) = managed(1, 128, m);
    add_loop(&c, "old", 0.25, 10);
    let id = c
        .register_asset_buffer(None, AudioBuffer::new(1, 8), SR)
        .unwrap();
    c.register_event(
        EventDefinition::new("short", BusId::MASTER)
            .with_priority(200)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_over_limit(VoicePolicy::Virtualize),
    )
    .unwrap();
    let old = c.play_event("old").unwrap();
    render(&mut r, 8);
    c.play_event("short").unwrap();
    let out = render(&mut r, 64);
    assert_eq!(out[8], 0.25);
    assert!(
        poll_events(&c)
            .iter()
            .all(|e| e.handle != old || e.kind == VoiceEventKind::Started)
    );
}

#[test]
fn cancelled_competitor_does_not_restart_the_fading_owner() {
    for delay in [0, 16] {
        let mut m = VoiceManagementConfig::new(2);
        m.virtualize_fade_ms = 1.;
        m.realize_fade_ms = 0.;
        let (c, mut r) = managed(1, 128, m);
        add_loop(&c, "old", 0.25, 10);
        add_loop(&c, "new", 0.75, 200);
        let old = c.play_event("old").unwrap();
        render(&mut r, 8);
        let new = c.play_event("new").unwrap();
        if delay != 0 {
            render(&mut r, delay);
        }
        c.stop_immediately(new).unwrap();
        assert!(render(&mut r, 64).iter().all(|&v| v == 0.25));
        assert!(
            poll_events(&c)
                .iter()
                .all(|e| e.handle != old || e.kind == VoiceEventKind::Started)
        );
    }
}

#[test]
fn elapsed_restore_keeps_unfinished_pitch_ramp() {
    let run = |park: bool| {
        let mut m = VoiceManagementConfig::new(2);
        m.realize_fade_ms = 0.;
        let (c, mut r) = managed(1, 256, m);
        let pcm = (0..1024).map(|i| i as f32 / 1024.).collect();
        let id = c
            .register_asset_buffer(None, AudioBuffer::from_planar(1, 1024, pcm), SR)
            .unwrap();
        c.register_event(
            EventDefinition::new("rpm", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_on_realize(RealizePolicy::PlayFromElapsedTime)
                .with_parameter_mapping(ParameterMapping::new(
                    "rpm",
                    VoiceParameterTarget::Pitch,
                    0.,
                    1.,
                    1.,
                    2.,
                )),
        )
        .unwrap();
        let h = c.play_event("rpm").unwrap();
        r.render_block(1);
        c.set_parameter("rpm", 1.).unwrap();
        if park {
            c.virtualize_voice(h).unwrap();
        }
        r.render_block(10);
        if park {
            c.realize_voice(h).unwrap();
        }
        render(&mut r, 320)
    };
    let expected = run(false);
    for (i, (a, b)) in expected.iter().zip(run(true)).enumerate() {
        assert_eq!(*a, b, "frame {i}");
    }
}

#[test]
fn finite_parameter_voice_batches_when_virtual_group_has_no_eligible_slots() {
    let mut policy = VoiceManagementConfig::new(32);
    policy.groups.push(VoiceGroupBudget::new(7, 1));
    let (c, mut r) = managed(8, 256, policy);
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 4096, vec![0.25; 4096]),
            SR,
        )
        .unwrap();
    let clip = ClipDefinition::new(c.asset(id).unwrap());
    c.register_event(
        EventDefinition::new("short", BusId::MASTER)
            .with_clip(clip.clone())
            .with_parameter_mapping(ParameterMapping::new(
                "gain",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                1.,
                2.,
            ))
            .with_parameter_mapping(ParameterMapping::new(
                "speed",
                VoiceParameterTarget::Pitch,
                0.,
                1.,
                1.,
                2.,
            )),
    )
    .unwrap();
    c.register_event(
        EventDefinition::new("ambience", BusId::MASTER)
            .with_clip(clip)
            .with_loop_mode(LoopMode::Loop)
            .with_voice_group(7),
    )
    .unwrap();
    c.play_event("short").unwrap();
    for _ in 1..32 {
        c.play_event("ambience").unwrap();
    }
    assert_eq!(render(&mut r, 256), vec![0.5; 256]);
    c.set_parameter("speed", 1.).unwrap();
    assert_eq!(render(&mut r, 256), vec![0.5; 256]);
    let d = c.voice_management_diagnostics();
    assert_eq!(d.virtual_voices, 30);
    assert_eq!(d.rendered_voice_blocks, 4);
}

#[test]
fn quiet_voice_cannot_take_a_slot_on_explicit_realize() {
    let (c, mut r) = managed(1, 64, VoiceManagementConfig::new(2));
    add_loop(&c, "low", 0.25, 1);
    add_loop(&c, "high", 0.5, 250);
    c.play_event("low").unwrap();
    let h = c
        .play_event_with("high", PlayOptions::new().with_volume(0.))
        .unwrap();
    render(&mut r, 64);
    c.realize_voice(h).unwrap();
    assert_eq!(render(&mut r, 64), vec![0.25; 64]);
    c.set_voice_volume(h, 1.).unwrap();
    c.realize_voice(h).unwrap();
    render(&mut r, 1);
    assert!(
        poll_events(&c)
            .iter()
            .any(|e| e.handle == h && e.kind == VoiceEventKind::Realized)
    );
    // A parked voice does not advance its user-volume smoother.
    c.virtualize_voice(h).unwrap();
    render(&mut r, 256);
    c.set_voice_volume(h, 0.).unwrap();
    c.realize_voice(h).unwrap();
    assert_eq!(render(&mut r, 64), vec![0.25; 64]);
}

#[test]
fn virtual_eof_inside_first_block_counts_towards_peak() {
    let (c, mut r) = managed(1, 64, VoiceManagementConfig::new(2));
    add_loop(&c, "high", 0.5, 250);
    let id = c
        .register_asset_buffer(None, AudioBuffer::new(1, 32), SR)
        .unwrap();
    c.register_event(
        EventDefinition::new("short", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_over_limit(VoicePolicy::Virtualize),
    )
    .unwrap();
    c.play_event("high").unwrap();
    c.play_event("short").unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().completed_voices, 1);
    assert_eq!(c.stats().peak_voices, 2);
}

#[test]
fn volume_ramp_handoff_is_sample_accurate_across_blocks() {
    // At -12 dB the threshold is crossed before the 5 ms ramp completes.
    for (threshold, ramp_frames) in [(-60., 240), (-12., 180)] {
        for block in [1, 64, 257, 512] {
            let mut settings = VoiceManagementConfig::new(2);
            settings.virtualize_below_db = threshold;
            settings.realize_above_db = threshold + 6.;
            settings.realize_fade_ms = 0.;
            let (c, mut r) = managed(1, block, settings);
            add_loop(&c, "low", 0.25, 1);
            add_loop(&c, "high", 0.5, 250);
            let low = c.play_event("low").unwrap();
            let high = c.play_event("high").unwrap();
            render(&mut r, 64);
            c.set_voice_volume(high, 0.).unwrap();
            let pcm = render(&mut r, 512);
            let ev = poll_events(&c);
            let at = ev
                .iter()
                .find(|e| e.handle == low && e.kind == VoiceEventKind::Realized)
                .unwrap();
            assert_eq!(
                at.sample_position,
                64 + ramp_frames as u64,
                "block={block}, threshold={threshold}"
            );
            assert!(pcm[ramp_frames..].iter().all(|&s| s == 0.25));
        }
    }
}

#[test]
fn play_from_elapsed_time_eof_is_block_split_invariant() {
    #[derive(Debug, PartialEq)]
    struct Run {
        samples: Vec<f32>,
        events: Vec<(VoiceEventKind, u64)>,
        stats: (u32, u32, u64, u64, u64),
    }

    fn run(step: usize, realize: bool) -> Run {
        let mut management = VoiceManagementConfig::new(3);
        management.virtualize_fade_ms = 0.0;
        management.realize_fade_ms = 0.0;
        let (control, mut renderer) = managed(1, 512, management);
        add_loop(&control, "blocker", 0.1, 200);
        let asset = control
            .register_asset_buffer(None, AudioBuffer::from_planar(1, 300, vec![0.25; 300]), SR)
            .unwrap();
        control
            .register_event(
                EventDefinition::new("travel", BusId::MASTER)
                    .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
                    .with_loop_mode(LoopMode::Once)
                    .with_fades(0.0, 0.0)
                    .with_over_limit(VoicePolicy::Virtualize)
                    .with_on_realize(RealizePolicy::PlayFromElapsedTime)
                    .with_priority(100),
            )
            .unwrap();
        let blocker = control.play_event("blocker").unwrap();
        let _travel = control.play_event("travel").unwrap();

        let mut samples = Vec::new();
        let mut position = 0usize;
        let mut stopped = false;
        while position < 400 {
            let mut next = (position + step).min(400);
            if realize && !stopped && next > 100 {
                next = 100;
            }
            samples.extend(render(&mut renderer, next - position));
            position = next;
            if realize && !stopped && position == 100 {
                control.stop_immediately(blocker).unwrap();
                stopped = true;
            }
        }
        let events = poll_events(&control)
            .into_iter()
            .map(|event| (event.kind, event.sample_position))
            .collect();
        let stats = control.stats();
        Run {
            samples,
            events,
            stats: (
                stats.active_voices,
                stats.virtual_voices,
                stats.completed_voices,
                stats.total_plays,
                stats.sample_position,
            ),
        }
    }

    use VoiceEventKind::*;
    for realize in [false, true] {
        let baseline = run(1, realize);
        if realize {
            assert_eq!(
                baseline.events,
                [
                    (Started, 0),
                    (Started, 0),
                    (Virtualized, 0),
                    (Finished, 100),
                    (Realized, 100),
                    (Finished, 300),
                ]
            );
            assert_eq!(baseline.stats, (0, 0, 2, 2, 400));
        } else {
            assert_eq!(
                baseline.events,
                [
                    (Started, 0),
                    (Started, 0),
                    (Virtualized, 0),
                    (Finished, 300),
                ]
            );
            assert_eq!(baseline.stats, (1, 0, 1, 2, 400));
        }
        for step in [64, 257] {
            assert_eq!(
                run(step, realize),
                baseline,
                "realize={realize} step={step} diverged from single-frame blocks"
            );
        }
    }
}

#[test]
fn scheduled_and_realize_notifications_report_exact_sample_positions() {
    // Scheduled is emitted at submission processing, Started at the target frame.
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 0.0;
    management.realize_fade_ms = 0.0;
    let (control, mut renderer) = managed(1, 512, management);
    add_loop(&control, "hit", 0.5, 128);
    let hit = control.schedule_event("hit", 70).unwrap();
    let _ = render(&mut renderer, 128);
    let events: Vec<_> = poll_events(&control)
        .into_iter()
        .map(|event| (event.handle, event.kind, event.sample_position))
        .collect();
    assert_eq!(
        events,
        [
            (hit, VoiceEventKind::Scheduled, 0),
            (hit, VoiceEventKind::Started, 70),
        ]
    );

    // Realization caused by a blocker fade ending mid-block reports that frame.
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 0.0;
    management.realize_fade_ms = 0.0;
    let (control, mut renderer) = managed(1, 512, management);
    add_loop(&control, "blocker", 0.1, 200);
    add_loop(&control, "target", 0.5, 100);
    let blocker = control.play_event("blocker").unwrap();
    let target = control.play_event("target").unwrap();
    let _ = render(&mut renderer, 64);
    let _ = poll_events(&control);

    control.stop_with_fade(blocker, fade_ms(70)).unwrap();
    let out = render(&mut renderer, 128);
    assert!(
        (out[70] - 0.5).abs() < 1e-4,
        "realize landed at wrong frame"
    );
    let events: Vec<_> = poll_events(&control)
        .into_iter()
        .map(|event| (event.handle, event.kind, event.sample_position))
        .collect();
    assert_eq!(
        events,
        [
            (blocker, VoiceEventKind::Finished, 134),
            (target, VoiceEventKind::Realized, 134),
        ]
    );
    assert_eq!(control.stats().virtual_voices, 0);
    assert_eq!(control.voice_management_diagnostics().real_voices, 1);
}

#[test]
fn fade_finishing_exactly_inside_block_updates_block_stats() {
    let (control, mut renderer) = managed(1, 64, VoiceManagementConfig::new(2));
    add_loop(&control, "tone", 0.5, 128);
    let handle = control.play_event("tone").unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.stats().sample_position, 64);

    control.stop_with_fade(handle, fade_ms(64)).unwrap();
    let out = render(&mut renderer, 64);
    assert!((out[0] - 0.5).abs() < 1e-5);
    assert!((out[63] - 0.5 / 64.0).abs() < 1e-5);
    let stats = control.stats();
    assert_eq!(
        (
            stats.active_voices,
            stats.virtual_voices,
            stats.scheduled_voices,
            stats.completed_voices,
            stats.last_block_frames,
        ),
        (0, 0, 0, 1, 64)
    );
    assert_eq!(stats.sample_position, 128);
    let events: Vec<_> = poll_events(&control)
        .into_iter()
        .map(|event| (event.handle, event.kind, event.sample_position))
        .collect();
    assert_eq!(
        events,
        [
            (handle, VoiceEventKind::Started, 0),
            (handle, VoiceEventKind::Finished, 128),
        ]
    );

    assert_eq!(render(&mut renderer, 64), vec![0.0; 64]);
    assert_eq!(control.stats().completed_voices, 1);
}

#[test]
fn stop_interrupts_virtualize_fade_without_revival() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 5.0;
    management.realize_fade_ms = 0.0;
    let (control, mut renderer) = managed(1, 64, management);
    add_loop(&control, "tone", 0.5, 128);
    let handle = control.play_event("tone").unwrap();
    let _ = render(&mut renderer, 64);

    control.virtualize_voice(handle).unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.stats().active_voices, 1);
    assert_eq!(control.stats().virtual_voices, 0);

    control.stop_with_fade(handle, fade_ms(480)).unwrap();
    let _ = render(&mut renderer, 600);
    let stats = control.stats();
    assert_eq!(
        (
            stats.active_voices,
            stats.virtual_voices,
            stats.completed_voices
        ),
        (0, 0, 1)
    );
    assert_eq!(stats.sample_position, 128 + 600);
    let events: Vec<_> = poll_events(&control)
        .into_iter()
        .map(|event| (event.handle, event.kind, event.sample_position))
        .collect();
    assert_eq!(
        events,
        [
            (handle, VoiceEventKind::Started, 0),
            (handle, VoiceEventKind::Finished, 128 + 480),
        ]
    );

    control.realize_voice(handle).unwrap();
    assert!(
        render(&mut renderer, 128)
            .iter()
            .all(|&sample| sample == 0.0)
    );
    let stats = control.stats();
    assert_eq!(
        (
            stats.active_voices,
            stats.virtual_voices,
            stats.completed_voices
        ),
        (0, 0, 1)
    );
}

#[test]
fn realized_real_slot_can_still_auto_virtualize() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_below_db = -20.0;
    management.realize_above_db = -10.0;
    management.virtualize_fade_ms = 0.0;
    management.realize_fade_ms = 0.0;
    let (control, mut renderer) = managed(1, 64, management);
    add_loop(&control, "tone", 0.5, 128);
    let handle = control.play_event("tone").unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.voice_management_diagnostics().real_voices, 1);

    control.virtualize_voice(handle).unwrap();
    let _ = render(&mut renderer, 64);
    assert_eq!(control.stats().virtual_voices, 1);

    control.realize_voice(handle).unwrap();
    let _ = render(&mut renderer, 64);
    let diagnostics = control.voice_management_diagnostics();
    assert_eq!(
        (diagnostics.real_voices, diagnostics.virtual_voices),
        (1, 0)
    );
    let _ = poll_events(&control);

    control.realize_voice(handle).unwrap();
    control.set_voice_volume(handle, 0.05).unwrap();
    let _ = render(&mut renderer, 320);
    let stats = control.stats();
    assert_eq!((stats.active_voices, stats.virtual_voices), (1, 1));
    let diagnostics = control.voice_management_diagnostics();
    assert_eq!(
        (diagnostics.real_voices, diagnostics.virtual_voices),
        (0, 1)
    );
    let events = poll_events(&control);
    assert!(
        events.iter().any(|event| {
            event.handle == handle
                && event.kind == VoiceEventKind::Virtualized
                && event.transition == Some(VoiceTransitionCause::BelowThreshold)
        }),
        "realized voice did not auto-virtualize: {events:?}"
    );
}
