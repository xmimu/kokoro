use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId, VoiceHandle};

fn audio() -> AudioConfig {
    AudioConfig {
        sample_rate: 48_000,
        channels: 1,
        max_block_size: 64,
    }
}

fn default_engine(real: usize) -> (EngineControl, EngineRenderer) {
    create_engine(EngineConfig::new(audio()).with_max_voices(real)).unwrap()
}

fn managed(real: usize, management: VoiceManagementConfig) -> (EngineControl, EngineRenderer) {
    create_engine_with_voice_management(
        EngineConfig::new(audio()).with_max_voices(real),
        management,
    )
    .unwrap()
}

fn loop_event(c: &EngineControl, name: &str, value: f32, priority: u8) -> EventDefinition {
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 64, vec![value; 64]),
            48_000,
        )
        .unwrap();
    EventDefinition::new(name, BusId::MASTER)
        .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
        .with_loop_mode(LoopMode::Loop)
        .with_fades(0.0, 0.0)
        .with_priority(priority)
}

fn render(r: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut samples = vec![0.0; frames];
    r.render_interleaved(&mut samples);
    samples
}

fn events(c: &EngineControl) -> Vec<VoiceEvent> {
    std::iter::from_fn(|| c.poll_voice_event()).collect()
}

fn has(events: &[VoiceEvent], handle: VoiceHandle, kind: VoiceEventKind) -> bool {
    events
        .iter()
        .any(|event| event.handle == handle && event.kind == kind)
}

#[test]
fn default_admission_steals_lowest_priority_and_oldest_equal_priority() {
    let (c, mut r) = default_engine(2);
    for (name, value, priority) in [("mid", 0.4, 100), ("low", 0.2, 10), ("high", 0.6, 200)] {
        c.register_event(loop_event(&c, name, value, priority))
            .unwrap();
    }

    let mid = c.play_event("mid").unwrap();
    let low = c.play_event("low").unwrap();
    render(&mut r, 64);
    let high = c.play_event("high").unwrap();
    let out = render(&mut r, 64);
    let ev = events(&c);
    assert!(has(&ev, low, VoiceEventKind::Stolen));
    assert!(!has(&ev, mid, VoiceEventKind::Stolen));
    assert!(!has(&ev, high, VoiceEventKind::Stolen));
    assert!((out[63] - 1.0).abs() < 1e-4, "got {}", out[63]);

    let (c, mut r) = default_engine(2);
    for name in ["tie-a", "tie-b", "tie-c"] {
        c.register_event(loop_event(&c, name, 0.5, 120)).unwrap();
    }
    // Legacy admission ignores gain when selecting the oldest equal priority voice.
    let oldest = c
        .play_event_with("tie-a", PlayOptions::new().with_volume(1.0))
        .unwrap();
    render(&mut r, 64);
    let newer = c
        .play_event_with("tie-b", PlayOptions::new().with_volume(0.4))
        .unwrap();
    render(&mut r, 64);
    let newest = c
        .play_event_with("tie-c", PlayOptions::new().with_volume(0.8))
        .unwrap();
    let out = render(&mut r, 64);
    let ev = events(&c);
    assert!(has(&ev, oldest, VoiceEventKind::Stolen));
    assert!(!has(&ev, newer, VoiceEventKind::Stolen));
    assert!(!has(&ev, newest, VoiceEventKind::Stolen));
    assert!((out[63] - 0.6).abs() < 1e-4, "got {}", out[63]);
}

#[test]
fn full_group_cannot_steal_another_group_and_exceed_its_cap() {
    let mut management = VoiceManagementConfig::new(3);
    management.groups = vec![VoiceGroupBudget::new(1, 1), VoiceGroupBudget::new(2, 1)];
    let (c, mut r) = managed(2, management);
    for (name, value, priority, group) in [
        ("g1-real", 0.25, 100, 1),
        ("g2-real", 0.5, 10, 2),
        ("g1-new", 0.9, 50, 1),
    ] {
        let event = loop_event(&c, name, value, priority).with_voice_group(group);
        c.register_event(event).unwrap();
    }
    let g1 = c.play_event("g1-real").unwrap();
    render(&mut r, 1);
    let g2 = c.play_event("g2-real").unwrap();
    render(&mut r, 1);
    let candidate = c.play_event("g1-new").unwrap();
    let out = render(&mut r, 64);
    let ev = events(&c);
    assert!(!has(&ev, g1, VoiceEventKind::Virtualized));
    assert!(!has(&ev, g2, VoiceEventKind::Virtualized));
    assert!(!has(&ev, g2, VoiceEventKind::Stolen));
    assert!(has(&ev, candidate, VoiceEventKind::Virtualized));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 2);
    assert_eq!(diagnostics.virtual_voices, 1);
    assert!((out[63] - 0.75).abs() < 1e-4, "got {}", out[63]);
}

#[test]
fn used_reserved_real_slot_is_protected_from_other_groups() {
    let mut management = VoiceManagementConfig::new(2);
    management
        .groups
        .push(VoiceGroupBudget::new(1, 1).with_reserved_real_voices(1));
    management.groups.push(VoiceGroupBudget::new(2, 1));
    let (c, mut r) = managed(1, management);
    c.register_event(loop_event(&c, "reserved", 0.25, 10).with_voice_group(1))
        .unwrap();
    c.register_event(loop_event(&c, "other", 0.5, 200).with_voice_group(2))
        .unwrap();
    let reserved = c.play_event("reserved").unwrap();
    render(&mut r, 1);
    assert_eq!(c.voice_management_diagnostics().real_voices, 1);

    let other = c.play_event("other").unwrap();
    let out = render(&mut r, 64);
    let ev = events(&c);
    assert!(!has(&ev, reserved, VoiceEventKind::Virtualized));
    assert!(!has(&ev, reserved, VoiceEventKind::Stolen));
    assert!(has(&ev, other, VoiceEventKind::Virtualized));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 1);
    assert_eq!(diagnostics.virtual_voices, 1);
    assert!((out[63] - 0.25).abs() < 1e-4, "got {}", out[63]);
}

#[test]
fn hot_reloaded_steal_oldest_across_groups_cannot_exceed_group_cap() {
    let mut management = VoiceManagementConfig::new(3);
    management.groups = vec![VoiceGroupBudget::new(1, 1), VoiceGroupBudget::new(2, 1)];
    let (c, mut r) = managed(2, management);
    c.register_event(
        loop_event(&c, "live", 0.25, 50)
            .with_voice_group(1)
            .with_concurrency(1, ConcurrencyMode::StealOldest),
    )
    .unwrap();
    c.register_event(loop_event(&c, "blocker", 0.5, 100).with_voice_group(2))
        .unwrap();
    let old = c.play_event("live").unwrap();
    render(&mut r, 1);
    let blocker = c.play_event("blocker").unwrap();
    render(&mut r, 1);

    c.replace_event(
        loop_event(&c, "live", 0.9, 10)
            .with_voice_group(2)
            .with_concurrency(1, ConcurrencyMode::StealOldest),
    )
    .unwrap();
    let replacement = c.play_event("live").unwrap();
    let out = render(&mut r, 64);
    let ev = events(&c);
    assert!(has(&ev, old, VoiceEventKind::Stolen));
    assert!(has(&ev, replacement, VoiceEventKind::Virtualized));
    assert!(!has(&ev, blocker, VoiceEventKind::Stolen));
    assert!(!has(&ev, blocker, VoiceEventKind::Virtualized));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 1);
    assert_eq!(diagnostics.virtual_voices, 1);
    assert!((out[63] - 0.5).abs() < 1e-4, "got {}", out[63]);
}

#[test]
fn dynamically_raised_virtual_voice_can_preempt_low_priority_real_loop() {
    let (c, mut r) = managed(1, VoiceManagementConfig::new(2));
    c.register_event(loop_event(&c, "low", 0.25, 100)).unwrap();
    c.register_event(loop_event(&c, "high", 0.5, 10)).unwrap();
    let low_object = c.create_audio_object().unwrap();
    let high_object = c.create_audio_object().unwrap();
    let low = c
        .post_event("low", low_object, EventParameters::default())
        .unwrap();
    render(&mut r, 64);
    let high = c
        .post_event("high", high_object, EventParameters::default())
        .unwrap();
    render(&mut r, 64);
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(
        (diagnostics.real_voices, diagnostics.virtual_voices),
        (1, 1)
    );

    c.set_object_importance(high_object, 200).unwrap();
    render(&mut r, 1);
    c.tick_logic();
    // Re-evaluation is periodic in the managed path; cover more than 20 ms.
    let out = render(&mut r, 2_400);
    let ev = events(&c);
    assert!(has(&ev, high.voice, VoiceEventKind::Realized));
    assert!(has(&ev, low.voice, VoiceEventKind::Virtualized));
    assert!(!has(&ev, low.voice, VoiceEventKind::Stolen));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 1);
    assert_eq!(diagnostics.virtual_voices, 1);
    assert!((out[2399] - 0.5).abs() < 0.02, "got {}", out[2399]);
}

#[test]
fn nonzero_fade_out_rejects_kill_short_sound() {
    let (c, mut r) = managed(1, VoiceManagementConfig::new(2));
    c.register_event(loop_event(&c, "old", 0.25, 10).with_fades(0.0, 10.0))
        .unwrap();
    c.register_event(
        loop_event(&c, "short", 0.75, 200)
            .with_loop_mode(LoopMode::Once)
            .with_over_limit(VoicePolicy::Kill),
    )
    .unwrap();
    let old = c.play_event("old").unwrap();
    render(&mut r, 64);
    c.stop(old).unwrap();
    render(&mut r, 1);
    let short = c.play_event("short").unwrap();
    let out = render(&mut r, 1);
    let ev = events(&c);
    assert!(has(&ev, short, VoiceEventKind::Rejected));
    assert!(!has(&ev, old, VoiceEventKind::Stolen));
    assert!(!has(&ev, short, VoiceEventKind::Started));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 1);
    assert_eq!(diagnostics.virtual_voices, 0);
    assert!((out[0] - 0.25).abs() < 0.01, "got {}", out[0]);

    let tail = render(&mut r, 600);
    assert!(tail[599].abs() < 1e-4);
    let silent = render(&mut r, 64);
    assert!(silent.iter().all(|sample| sample.abs() < 1e-4));
    let stats = c.stats();
    assert_eq!(stats.active_voices, 0);
    assert_eq!(stats.total_plays, 1);
    assert_eq!(stats.completed_voices, 1);
    assert_eq!(stats.stolen_voices, 0);
    assert_eq!(stats.rejected_plays, 1);
}

#[test]
fn virtualizable_high_priority_loop_waits_for_fade_out_handoff() {
    let (c, mut r) = managed(1, VoiceManagementConfig::new(2));
    c.register_event(loop_event(&c, "old", 0.25, 10).with_fades(0.0, 10.0))
        .unwrap();
    c.register_event(loop_event(&c, "new", 0.5, 200)).unwrap();
    let old = c.play_event("old").unwrap();
    render(&mut r, 64);
    c.stop(old).unwrap();
    render(&mut r, 1);
    let new = c.play_event("new").unwrap();
    let handoff = render(&mut r, 1);
    let ev = events(&c);
    assert!(!has(&ev, old, VoiceEventKind::Stolen));
    assert!(!has(&ev, old, VoiceEventKind::Virtualized));
    assert!(has(&ev, new, VoiceEventKind::Virtualized));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 1);
    assert_eq!(diagnostics.virtual_voices, 1);
    assert!((handoff[0] - 0.25).abs() < 0.01, "got {}", handoff[0]);

    let out = render(&mut r, 800);
    let ev = events(&c);
    assert!(has(&ev, old, VoiceEventKind::Finished));
    assert!(has(&ev, new, VoiceEventKind::Realized));
    assert!(!has(&ev, old, VoiceEventKind::Stolen));
    assert!(!has(&ev, new, VoiceEventKind::Stolen));
    let diagnostics = c.voice_management_diagnostics();
    assert_eq!(diagnostics.real_voices, 1);
    assert_eq!(diagnostics.virtual_voices, 0);
    assert!((out[799] - 0.5).abs() < 0.01, "got {}", out[799]);
}

#[test]
fn virtualize_fade_rejects_short_and_delays_loop_until_exact_boundary() {
    let mut management = VoiceManagementConfig::new(3);
    management.virtualize_fade_ms = 1.0;
    management.realize_fade_ms = 0.0;
    let (c, mut r) = managed(1, management);
    c.register_event(loop_event(&c, "old", 0.25, 10)).unwrap();
    c.register_event(loop_event(&c, "new", 0.5, 200)).unwrap();
    c.register_event(loop_event(&c, "short", 0.75, 220).with_loop_mode(LoopMode::Once))
        .unwrap();
    let old = c.play_event("old").unwrap();
    render(&mut r, 1);
    let short = c.play_event("short").unwrap();
    assert_eq!(render(&mut r, 2), [0.25; 2]);
    assert!(has(&events(&c), short, VoiceEventKind::Rejected));
    let new = c.play_event("new").unwrap();
    let samples = render(&mut r, 64);
    assert_eq!(samples[0], 0.25);
    assert!(samples[47] > 0.0 && samples[47] < 0.01);
    assert_eq!(samples[48..], [0.5; 16]);
    let ev = events(&c);
    assert!(ev.iter().any(|e| e.handle == old
        && e.kind == VoiceEventKind::Virtualized
        && e.sample_position == 51));
    assert!(
        ev.iter().any(|e| e.handle == new
            && e.kind == VoiceEventKind::Realized
            && e.sample_position == 51)
    );
}

#[test]
fn silent_request_cannot_steal_or_start_cooldown() {
    let (c, mut r) = managed(1, VoiceManagementConfig::new(2));
    c.register_event(loop_event(&c, "old", 0.25, 10).with_loop_mode(LoopMode::Once))
        .unwrap();
    let mut hit = loop_event(&c, "hit", 0.5, 200).with_loop_mode(LoopMode::Once);
    hit.cooldown_ms = 1000.0;
    c.register_event(hit).unwrap();
    c.play_event("old").unwrap();
    let quiet = c
        .play_event_with("hit", PlayOptions::new().with_volume(0.0))
        .unwrap();
    assert_eq!(render(&mut r, 4), [0.25; 4]);
    assert!(
        events(&c)
            .iter()
            .any(|e| e.handle == quiet && e.reason == Some(VoiceRejectReason::BelowThreshold))
    );
    assert_eq!(c.stats().stolen_voices, 0);
    c.play_event("hit").unwrap();
    assert_eq!(render(&mut r, 1), [0.5]);
    assert_eq!(c.stats().total_plays, 2);
}
