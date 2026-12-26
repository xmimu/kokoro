use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn engine(limit: usize) -> (EngineControl, EngineRenderer) {
    engine_with(limit, VoiceManagementConfig::new(limit))
}

fn engine_with(
    _limit: usize,
    management: VoiceManagementConfig,
) -> (EngineControl, EngineRenderer) {
    let config = EngineConfig::new(AudioConfig {
        channels: 1,
        ..Default::default()
    })
    .with_max_voices(1);
    let (c, r) = create_engine_with_voice_management(config, management).unwrap();
    for (name, samples, mode, priority) in [
        ("water", vec![0.1, 0.2, 0.3], LoopMode::Loop, 1),
        ("hit", vec![0.8; 3], LoopMode::Once, 200),
    ] {
        let id = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, samples.len(), samples),
                48000,
            )
            .unwrap();
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
                .with_loop_mode(mode)
                .with_priority(priority),
        )
        .unwrap();
    }
    (c, r)
}

#[test]
fn hysteresis_virtualizes_and_realizes_only_above_recovery_threshold() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_below_db = -20.0;
    management.realize_above_db = -10.0;
    let (c, mut r) = engine_with(2, management);
    let quiet_asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 4, vec![0.5; 4]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("quiet", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(quiet_asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let quiet = c
        .play_event_with("quiet", PlayOptions::new().with_volume(0.05))
        .unwrap();
    assert_eq!(render(&mut r, 1), [0.0]);
    assert_eq!(c.stats().virtual_voices, 1);

    c.set_voice_volume(quiet, 0.2).unwrap(); // -14 dB: hysteresis band, stays virtual.
    assert_eq!(render(&mut r, 1), [0.0]);
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_voice_volume(quiet, 0.5).unwrap(); // -6 dB: eligible to realize.
    let recovered = render(&mut r, 240);
    assert_eq!(recovered.last().copied(), Some(0.25));
    assert_eq!(c.stats().virtual_voices, 0);
}

#[test]
fn group_real_budget_is_hard_for_loops_and_finite_events() {
    let mut management = VoiceManagementConfig::new(3);
    management.groups.push(VoiceGroupBudget {
        id: 7,
        max_real_voices: 1,
    });
    let (c, mut r) = engine_with(3, management);
    for (name, samples, mode, volume) in [
        ("g1", vec![0.1; 4], LoopMode::Loop, 1.0),
        ("g2", vec![0.2; 4], LoopMode::Loop, 1.0),
        ("g3", vec![0.3; 4], LoopMode::Once, 1.0),
    ] {
        let asset = c
            .register_asset_buffer(
                None,
                AudioBuffer::from_planar(1, samples.len(), samples),
                48000,
            )
            .unwrap();
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                .with_loop_mode(mode)
                .with_priority(100)
                .with_volume(volume)
                .with_voice_group(7),
        )
        .unwrap();
    }
    let first = c.play_event("g1").unwrap();
    let second = c.play_event("g2").unwrap();
    assert_eq!(render(&mut r, 1), [0.2]);
    assert_eq!(c.stats().virtual_voices, 1);
    assert_eq!(c.stats().stolen_voices, 0);

    let finite = c.play_event("g3").unwrap();
    render(&mut r, 1);
    let rejected = std::iter::from_fn(|| c.poll_voice_event())
        .find(|event| event.handle == finite)
        .unwrap();
    assert_eq!(rejected.kind, VoiceEventKind::Rejected);
    assert_eq!(c.stats().virtual_voices, 1);
    assert_ne!(first, second);
}

#[test]
fn equal_priority_realization_uses_estimated_gain_then_stable_handle() {
    let (c, mut r) = engine(3);
    c.play_event("hit").unwrap();
    let low_asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 2, vec![0.1; 2]), 48000)
        .unwrap();
    let high_asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 2, vec![0.7; 2]), 48000)
        .unwrap();
    for (name, asset, volume) in [("low", low_asset, 0.2), ("high", high_asset, 1.0)] {
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
                .with_loop_mode(LoopMode::Loop)
                .with_priority(50)
                .with_volume(volume),
        )
        .unwrap();
    }
    c.play_event("low").unwrap();
    c.play_event("high").unwrap();
    render(&mut r, 3);
    // The finite blocker released R; the louder virtual candidate wins the slot.
    let recovered = render(&mut r, 240);
    assert_eq!(recovered.last().copied(), Some(0.7));
    assert_eq!(c.stats().virtual_voices, 1);
}

fn render(r: &mut EngineRenderer, n: usize) -> Vec<f32> {
    let mut samples = vec![0.; n];
    r.render_interleaved(&mut samples);
    samples
}

#[test]
fn scheduled_handoff_restarts_at_exact_eof_without_retriggering() {
    use VoiceEventKind::*;
    for block in [1, 2, 4, 64, 257] {
        let (c, mut r) = engine(2);
        let water = c.play_event("water").unwrap();
        let hit = c.schedule_event("hit", 2).unwrap();
        let mut samples = [0.; 246];
        for chunk in samples.chunks_mut(block) {
            r.render_interleaved(chunk);
        }
        assert_eq!(&samples[..5], &[0.1, 0.2, 0.8, 0.8, 0.8]);
        assert!(samples[5] > 0.0 && samples[5] < 0.01);
        assert_eq!(samples[245], 0.1);
        let events: Vec<_> = std::iter::from_fn(|| c.poll_voice_event())
            .map(|e| (e.handle, e.kind))
            .collect();
        assert_eq!(
            events,
            [
                (water, Started),
                (hit, Scheduled),
                (water, Virtualized),
                (hit, Started),
                (hit, Finished),
                (water, Realized)
            ]
        );
        assert_eq!(c.stats().total_plays, 2);
        assert_eq!(c.stats().stolen_voices, 0);
        c.stop_with_fade(water, 0.).unwrap();
        assert_eq!(render(&mut r, 3), [0.; 3]);
    }
}

#[test]
fn stopped_virtual_loop_cannot_return_even_with_fade() {
    for direct in [false, true] {
        let (c, mut r) = engine(2);
        if direct {
            c.play_event("hit").unwrap();
        }
        let water = c.play_event("water").unwrap();
        if !direct {
            r.render_block(1);
            c.play_event("hit").unwrap();
        }
        assert_eq!(render(&mut r, 1), [0.8]);
        assert_eq!(c.stats().virtual_voices, 1);
        assert_eq!(c.stats().active_voices, 2);
        c.stop_with_fade(water, 100.).unwrap();
        assert_eq!(render(&mut r, 5), [0.8, 0.8, 0., 0., 0.]);
        assert_eq!(c.stats().active_voices, 0);
        assert_eq!(c.stats().virtual_voices, 0);
        assert_eq!(c.stats().completed_voices, 2);
    }
}

#[test]
fn reservations_share_capacity_and_cancellation_frees_it() {
    let (c, mut r) = engine(2);
    c.play_event("water").unwrap();
    let later = c.schedule_event("hit", 10).unwrap();
    let denied = c.play_event("hit").unwrap();
    assert_eq!(render(&mut r, 2), [0.1, 0.2]);
    let event = std::iter::from_fn(|| c.poll_voice_event())
        .find(|e| e.handle == denied)
        .unwrap();
    assert_eq!(event.reason, Some(VoiceRejectReason::LogicalCapacity));
    c.stop(later).unwrap();
    c.play_event("hit").unwrap();
    let recovered = render(&mut r, 244);
    assert_eq!(&recovered[..3], &[0.8, 0.8, 0.8]);
    assert!(recovered[3] > 0.0 && recovered[3] < 0.01);
    assert_eq!(recovered[243], 0.1);
}

#[test]
fn invalid_logical_capacity_fails_before_allocation() {
    for limit in [0, 1, usize::MAX] {
        assert!(matches!(
            create_engine_with_voice_management(
                EngineConfig::default().with_max_voices(2),
                VoiceManagementConfig {
                    max_logical_voices: limit,
                    ..VoiceManagementConfig::new(limit)
                }
            ),
            Err(EngineError::InvalidConfig(_))
        ));
    }
}
