use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn engine(limit: usize) -> (EngineControl, EngineRenderer) {
    let config = EngineConfig::new(AudioConfig {
        channels: 1,
        ..Default::default()
    })
    .with_max_voices(1);
    let (c, r) = create_engine_with_voice_management(
        config,
        VoiceManagementConfig {
            max_logical_voices: limit,
        },
    )
    .unwrap();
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
        let mut samples = [0.; 9];
        for chunk in samples.chunks_mut(block) {
            r.render_interleaved(chunk);
        }
        assert_eq!(samples, [0.1, 0.2, 0.8, 0.8, 0.8, 0.1, 0.2, 0.3, 0.1]);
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
    assert_eq!(render(&mut r, 4), [0.8, 0.8, 0.8, 0.1]);
}

#[test]
fn invalid_logical_capacity_fails_before_allocation() {
    for limit in [0, 1, usize::MAX] {
        assert!(matches!(
            create_engine_with_voice_management(
                EngineConfig::default().with_max_voices(2),
                VoiceManagementConfig {
                    max_logical_voices: limit
                }
            ),
            Err(EngineError::InvalidConfig(_))
        ));
    }
}
