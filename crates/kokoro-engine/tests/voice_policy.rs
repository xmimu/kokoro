use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kokoro_dsp::AudioEffect;
use kokoro_engine::*;
use kokoro_types::{AudioBuffer, AudioConfig, BusId, VoiceHandle};

fn audio() -> AudioConfig {
    AudioConfig {
        channels: 1,
        max_block_size: 64,
        ..Default::default()
    }
}

fn managed(
    real: usize,
    _logical: usize,
    management: VoiceManagementConfig,
) -> (EngineControl, EngineRenderer) {
    create_engine_with_voice_management(
        EngineConfig::new(audio()).with_max_voices(real),
        management,
    )
    .unwrap()
}

fn event_with_samples(
    c: &EngineControl,
    name: &str,
    samples: Vec<f32>,
    mode: LoopMode,
) -> EventDefinition {
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, samples.len(), samples),
            48_000,
        )
        .unwrap();
    EventDefinition::new(name, BusId::MASTER)
        .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
        .with_loop_mode(mode)
        .with_fades(0.0, 0.0)
        .with_priority(128)
}

fn render(r: &mut EngineRenderer, frames: usize) -> Vec<f32> {
    let mut samples = vec![0.0; frames];
    r.render_interleaved(&mut samples);
    samples
}

fn events(c: &EngineControl) -> Vec<(VoiceHandle, VoiceEventKind)> {
    std::iter::from_fn(|| c.poll_voice_event())
        .map(|event| (event.handle, event.kind))
        .collect()
}

#[test]
fn direct_realize_policy_survives_registration_and_finite_validation() {
    let (c, _r) = managed(1, 2, VoiceManagementConfig::new(2));
    let mut event = event_with_samples(&c, "loop", vec![0.5; 32], LoopMode::Loop);
    event.on_realize = RealizePolicy::Resume;
    let id = c.register_event(event.clone()).unwrap();
    assert_eq!(c.event(id).unwrap().on_realize, RealizePolicy::Resume);
    event.name = "finite".into();
    event.loop_mode = LoopMode::Once;
    event.over_limit = VoicePolicy::Virtualize;
    assert!(matches!(
        c.register_event(event),
        Err(EngineError::InvalidValue(_))
    ));
}

struct InspectOnDrop(EngineControl);
impl AudioEffect for InspectOnDrop {
    fn name(&self) -> &'static str {
        "inspect"
    }
    fn prepare(&mut self, _: &AudioConfig) {}
    fn process(&mut self, _: &mut AudioBuffer, _: usize) {}
    fn reset(&mut self) {}
    fn resident_bytes(&self) -> usize {
        100
    }
}
impl Drop for InspectOnDrop {
    fn drop(&mut self) {
        let _ = self.0.memory_usage_bytes();
    }
}

#[test]
fn renderer_shutdown_reclaims_retired_effects_holding_control_handles() {
    for control_first in [false, true] {
        let (c, mut r) = create_engine(EngineConfig::new(audio())).unwrap();
        let event = event_with_samples(&c, "short", vec![1.], LoopMode::Once);
        let asset = Arc::downgrade(&event.clips[0].asset);
        c.register_event(event).unwrap();
        let h = c.play_event("short").unwrap();
        c.add_voice_effect(h, Box::new(InspectOnDrop(c.clone())))
            .unwrap();
        r.render_block(1);
        assert_eq!(c.stats().completed_voices, 1);
        if control_first {
            drop(c);
            drop(r);
        } else {
            drop(r);
            drop(c);
        }
        assert!(asset.upgrade().is_none());
    }
}

#[test]
fn full_queue_releases_effect_without_holding_state_or_leaking_budget() {
    let (c, r) = create_engine(EngineConfig::new(audio()).with_max_commands(1)).unwrap();
    let mut renderer = Some(r);
    c.register_event(event_with_samples(
        &c,
        "loop",
        vec![0.5; 32],
        LoopMode::Loop,
    ))
    .unwrap();
    let handle = c.play_event("loop").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let producer = c.clone();
    std::thread::spawn(move || {
        let effect = Box::new(InspectOnDrop(producer.clone()));
        let _ = tx.send(producer.add_voice_effect(handle, effect));
    });
    let result = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(matches!(result, Err(EngineError::CommandQueueFull)));
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 0);
    for closed in [false, true] {
        let (tx, rx) = std::sync::mpsc::channel();
        let producer = c.clone();
        std::thread::spawn(move || {
            let effect = Box::new(InspectOnDrop(producer.clone()));
            let _ = tx.send(producer.add_bus_effect(BusId::MASTER, effect));
        });
        let result = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        if closed {
            assert!(matches!(result, Err(EngineError::Closed)));
        } else {
            assert!(matches!(result, Err(EngineError::CommandQueueFull)));
            drop(renderer.take());
        }
    }
}

#[test]
fn finite_frozen_policy_needs_timeout_even_for_host_only_virtualization() {
    let (c, _r) = managed(1, 1, VoiceManagementConfig::new(1));
    for policy in [RealizePolicy::Resume, RealizePolicy::Restart] {
        let event =
            event_with_samples(&c, "short", vec![0.5; 48], LoopMode::Once).with_on_realize(policy);
        assert!(matches!(
            c.register_event(event),
            Err(EngineError::InvalidValue(_))
        ));
    }
}

#[test]
fn source_count_excludes_effect_tail() {
    let (c, mut r) = managed(1, 1, VoiceManagementConfig::new(1));
    c.register_event(event_with_samples(&c, "tone", vec![1.], LoopMode::Once))
        .unwrap();
    let h = c.play_event("tone").unwrap();
    c.add_voice_effect(h, Box::new(kokoro_dsp::Delay::new(1., 0., 1.)))
        .unwrap();
    assert_eq!(render(&mut r, 64)[48], 1.);
    assert_eq!(c.voice_management_diagnostics().source_frames_read, 1);
}

#[test]
fn renderer_shutdown_balances_queued_live_and_retired_voice_effects() {
    let (c, mut r) = managed(1, 3, VoiceManagementConfig::new(3));
    c.register_event(event_with_samples(&c, "fx", vec![0.5; 256], LoopMode::Loop))
        .unwrap();
    let add = || {
        let h = c.play_event("fx").unwrap();
        c.add_voice_effect(h, Box::new(kokoro_dsp::Gain::new(1.)))
            .unwrap();
        h
    };
    let first = add();
    add();
    r.render_block(8);
    c.stop_immediately(first).unwrap();
    r.render_block(8);
    add();
    assert!(c.voice_management_diagnostics().resident_effect_bytes > 0);
    drop(r);
    c.maintain();
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 0);
    assert!(matches!(
        c.add_voice_effect(first, Box::new(kokoro_dsp::Gain::new(1.))),
        Err(EngineError::Closed)
    ));
}

#[test]
fn policy_configuration_is_validated() {
    let (c, _r) = create_engine(EngineConfig::new(audio())).unwrap();
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 8, vec![0.5; 8]), 48_000)
        .unwrap();
    let clip = ClipDefinition::new(c.asset(asset).unwrap());
    let bad_over = EventDefinition::new("bad-over", BusId::MASTER)
        .with_clip(clip.clone())
        .with_over_limit(VoicePolicy::ContinueToPlay);
    assert!(matches!(
        c.register_event(bad_over),
        Err(EngineError::InvalidValue(_))
    ));
    let mut bad_finite = EventDefinition::new("bad-finite", BusId::MASTER)
        .with_clip(clip.clone())
        .with_loop_mode(LoopMode::Once)
        .with_over_limit(VoicePolicy::Virtualize)
        .with_on_realize(RealizePolicy::Restart);
    assert!(matches!(
        c.register_event(bad_finite.clone()),
        Err(EngineError::InvalidValue(_))
    ));
    bad_finite.max_virtual_ms = Some(0.0);
    assert!(matches!(
        c.register_event(bad_finite.clone()),
        Err(EngineError::InvalidValue(_))
    ));
    bad_finite.max_virtual_ms = Some(10.0);
    assert!(c.register_event(bad_finite).is_ok());
    let ok = EventDefinition::new("elapsed", BusId::MASTER)
        .with_clip(clip)
        .with_loop_mode(LoopMode::Once)
        .with_over_limit(VoicePolicy::Virtualize)
        .with_on_realize(RealizePolicy::PlayFromElapsedTime);
    assert!(c.register_event(ok).is_ok());
}

#[test]
fn below_threshold_policies_continue_kill_and_virtualize() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_below_db = -20.0;
    management.realize_above_db = -10.0;
    let (c, mut r) = managed(1, 2, management);
    for (name, policy) in [
        ("continue", VoicePolicy::ContinueToPlay),
        ("kill", VoicePolicy::Kill),
        ("default", VoicePolicy::KillIfFiniteElseVirtual),
    ] {
        let event = event_with_samples(&c, name, vec![0.5; 32], LoopMode::Loop)
            .with_below_threshold(policy);
        c.register_event(event).unwrap();
    }
    let cont = c
        .play_event_with("continue", PlayOptions::new().with_volume(0.05))
        .unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 0);
    assert_eq!(c.stats().active_voices, 1);
    assert!(render(&mut r, 16).iter().any(|sample| sample.abs() > 1e-4));
    c.stop_immediately(cont).unwrap();
    render(&mut r, 1);
    let _ = events(&c);

    let killed = c
        .play_event_with("kill", PlayOptions::new().with_volume(0.05))
        .unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().active_voices, 0);
    assert_eq!(c.stats().virtual_voices, 0);
    assert_eq!(c.stats().completed_voices, 1);
    let rejected = c.poll_voice_event().unwrap();
    assert_eq!(
        (rejected.handle, rejected.kind),
        (killed, VoiceEventKind::Rejected)
    );
    assert_eq!(rejected.reason, Some(VoiceRejectReason::BelowThreshold));

    let default = c
        .play_event_with("default", PlayOptions::new().with_volume(0.05))
        .unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 1);
    assert!(events(&c).contains(&(default, VoiceEventKind::Virtualized)));
}

#[test]
fn over_limit_kill_rejects_but_virtualize_is_admitted_virtual() {
    let mut management = VoiceManagementConfig::new(3);
    management.groups.push(VoiceGroupBudget::new(1, 1));
    let (c, mut r) = managed(1, 3, management);
    c.register_event(
        event_with_samples(&c, "blocker", vec![0.4; 32], LoopMode::Loop)
            .with_voice_group(1)
            .with_priority(200),
    )
    .unwrap();
    c.register_event(
        event_with_samples(&c, "kill", vec![0.2; 32], LoopMode::Loop)
            .with_over_limit(VoicePolicy::Kill)
            .with_priority(10),
    )
    .unwrap();
    c.register_event(
        event_with_samples(&c, "virtual", vec![0.2; 32], LoopMode::Loop)
            .with_over_limit(VoicePolicy::Virtualize)
            .with_priority(10),
    )
    .unwrap();
    c.play_event("blocker").unwrap();
    let killed = c.play_event("kill").unwrap();
    render(&mut r, 1);
    assert!(events(&c).contains(&(killed, VoiceEventKind::Rejected)));
    assert_eq!(c.stats().rejected_plays, 1);
    assert_eq!(c.stats().active_voices, 1);
    let virt = c.play_event("virtual").unwrap();
    render(&mut r, 1);
    assert_eq!(c.stats().active_voices, 2);
    assert_eq!(c.stats().virtual_voices, 1);
    assert!(events(&c).contains(&(virt, VoiceEventKind::Virtualized)));
}

#[test]
fn finite_play_from_elapsed_time_advances_while_virtual_and_finishes_at_eof() {
    let management = VoiceManagementConfig::new(2);
    let (c, mut r) = managed(1, 2, management);
    c.register_event(
        event_with_samples(&c, "blocker", vec![0.1; 32], LoopMode::Loop).with_priority(200),
    )
    .unwrap();
    let mut samples = vec![0.25; 2400];
    samples.extend(vec![0.75; 2400]);
    c.register_event(
        event_with_samples(&c, "travel", samples, LoopMode::Once)
            .with_over_limit(VoicePolicy::Virtualize)
            .with_priority(100),
    )
    .unwrap();
    let blocker = c.play_event("blocker").unwrap();
    let travel = c.play_event("travel").unwrap();
    render(&mut r, 2400);
    assert_eq!(c.stats().virtual_voices, 1);
    c.stop_immediately(blocker).unwrap();
    let out = render(&mut r, 320);
    assert!((out[260] - 0.75).abs() < 0.02, "got {}", out[260]);
    assert!(events(&c).contains(&(travel, VoiceEventKind::Realized)));
    let _ = c.stop_all();

    let (c, mut r) = managed(1, 2, VoiceManagementConfig::new(2));
    c.register_event(
        event_with_samples(&c, "blocker2", vec![0.1; 32], LoopMode::Loop).with_priority(200),
    )
    .unwrap();
    c.register_event(
        event_with_samples(&c, "short", vec![0.5; 200], LoopMode::Once)
            .with_over_limit(VoicePolicy::Virtualize)
            .with_priority(100),
    )
    .unwrap();
    c.play_event("blocker2").unwrap();
    let short = c.play_event("short").unwrap();
    render(&mut r, 320);
    assert_eq!(c.stats().virtual_voices, 0);
    assert_eq!(c.stats().active_voices, 1);
    assert_eq!(c.stats().completed_voices, 1);
    assert!(events(&c).contains(&(short, VoiceEventKind::Finished)));
}

#[test]
fn finite_restart_resume_requires_timeout_and_pause_freezes_it() {
    let (c, mut r) = managed(1, 2, VoiceManagementConfig::new(2));
    c.register_event(
        event_with_samples(&c, "blocker", vec![0.1; 32], LoopMode::Loop).with_priority(200),
    )
    .unwrap();
    c.register_event(
        event_with_samples(&c, "resume", vec![0.5; 1000], LoopMode::Once)
            .with_over_limit(VoicePolicy::Virtualize)
            .with_on_realize(RealizePolicy::Resume)
            .with_max_virtual_ms(10.0)
            .with_priority(100),
    )
    .unwrap();
    c.play_event("blocker").unwrap();
    let finite = c.play_event("resume").unwrap();
    render(&mut r, 100);
    c.pause(finite).unwrap();
    render(&mut r, 1000);
    assert_eq!(c.stats().virtual_voices, 1);
    assert_eq!(c.stats().active_voices, 2);
    assert_eq!(c.voice_management_diagnostics().paused_voices, 1);
    c.resume(finite).unwrap();
    render(&mut r, 400);
    assert_eq!(c.stats().virtual_voices, 0);
    assert_eq!(c.stats().active_voices, 1);
    assert_eq!(c.stats().completed_voices, 1);
    assert!(events(&c).contains(&(finite, VoiceEventKind::Finished)));
}

#[test]
fn loop_restart_and_resume_follow_on_realize_policy() {
    fn sample_after_restore(policy: RealizePolicy) -> f32 {
        let (c, mut r) = managed(1, 2, VoiceManagementConfig::new(2));
        let mut samples = vec![0.25; 1000];
        samples.extend(vec![0.75; 1000]);
        c.register_event(
            event_with_samples(&c, "loop", samples, LoopMode::Loop).with_on_realize(policy),
        )
        .unwrap();
        let handle = c.play_event("loop").unwrap();
        render(&mut r, 1200);
        c.virtualize_voice(handle).unwrap();
        render(&mut r, 500);
        assert_eq!(c.stats().virtual_voices, 1);
        c.realize_voice(handle).unwrap();
        let out = render(&mut r, 500);
        // 5 ms fade-in is complete by frame 300.
        out[300]
    }
    let resumed = sample_after_restore(RealizePolicy::Resume);
    assert!((resumed - 0.75).abs() < 0.02, "resumed {resumed}");
    let restarted = sample_after_restore(RealizePolicy::Restart);
    assert!((restarted - 0.25).abs() < 0.02, "restarted {restarted}");
}

#[test]
fn fully_weighted_silent_snapshot_cannot_steal_the_only_real_voice() {
    let (c, mut r) = managed(1, 2, VoiceManagementConfig::new(2));
    let quiet = c.create_bus("quiet", None).unwrap();
    c.set_bus_volume(quiet, 0.).unwrap();
    c.save_snapshot("silent").unwrap();
    c.set_bus_volume(quiet, 1.).unwrap();
    c.push_snapshot("silent", 0, 1., 0.).unwrap();
    render(&mut r, 300);

    c.register_event(event_with_samples(
        &c,
        "tone",
        vec![0.5; 64],
        LoopMode::Once,
    ))
    .unwrap();
    let live = c.play_event("tone").unwrap();
    render(&mut r, 1);
    let silent = c
        .play_event_with("tone", PlayOptions::new().on_bus(quiet).with_priority(200))
        .unwrap();
    assert_eq!(render(&mut r, 16), vec![0.5; 16]);
    assert_eq!(
        events(&c),
        [
            (live, VoiceEventKind::Started),
            (silent, VoiceEventKind::Rejected)
        ]
    );
    assert_eq!(c.stats().stolen_voices, 0);
}

#[test]
fn route_gain_honors_bus_volume_mute_solo_and_send_bypass() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_below_db = -20.0;
    management.realize_above_db = -10.0;
    let (c, mut r) = managed(1, 2, management);
    let group = c.create_bus("Group", None).unwrap();
    let sfx = c.create_bus("SFX", Some(group)).unwrap();
    let other = c.create_bus("Other", None).unwrap();
    let reverb = c.create_bus("Reverb", None).unwrap();
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![0.5; 32]), 48_000)
        .unwrap();
    c.register_event(
        EventDefinition::new("bus-loop", sfx)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let handle = c.play_event("bus-loop").unwrap();
    render(&mut r, 1);
    assert_eq!(c.stats().virtual_voices, 0);

    c.set_bus_volume(sfx, 0.05).unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_bus_volume(sfx, 1.0).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 0);

    c.set_bus_mute(sfx, true).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_bus_mute(sfx, false).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 0);

    c.set_bus_solo(other, true).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_bus_solo(other, false).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 0);

    // Route SFX under Group and send it to Reverb; muting Group still leaves
    // the post-fader send path audible until the send is removed.
    c.set_bus_send(sfx, reverb, 1.0).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 0);
    c.set_bus_mute(group, true).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 0);
    c.remove_bus_send(sfx, reverb).unwrap();
    render(&mut r, 64);
    assert_eq!(c.stats().virtual_voices, 1);
    let _ = handle;
}

#[test]
fn reserved_real_budget_is_protected_and_can_be_borrowed_by_virtualizable_voices() {
    let mut management = VoiceManagementConfig::new(3);
    management
        .groups
        .push(VoiceGroupBudget::new(1, 2).with_reserved_real_voices(1));
    management.groups.push(VoiceGroupBudget::new(2, 3));
    let (c, mut r) = managed(2, 3, management);
    c.register_event(
        event_with_samples(&c, "reserved", vec![0.5; 32], LoopMode::Loop)
            .with_voice_group(1)
            .with_priority(10),
    )
    .unwrap();
    c.register_event(
        event_with_samples(&c, "borrow", vec![0.2; 32], LoopMode::Loop)
            .with_voice_group(2)
            .with_priority(200),
    )
    .unwrap();
    // Virtualizable group 2 may borrow the reserved slot while group 1 is idle.
    let b1 = c.play_event("borrow").unwrap();
    let b2 = c.play_event("borrow").unwrap();
    render(&mut r, 1);
    assert_eq!(c.stats().virtual_voices, 0);
    // Group 1 now claims its reserved slot by displacing a lower-priority group 2 loop.
    let a = c.play_event("reserved").unwrap();
    render(&mut r, 1);
    let ev = events(&c);
    let virtualized: Vec<_> = ev
        .iter()
        .filter(|(_, kind)| *kind == VoiceEventKind::Virtualized)
        .map(|(handle, _)| *handle)
        .collect();
    assert_eq!(virtualized.len(), 1);
    assert!(b1 == virtualized[0] || b2 == virtualized[0]);
    assert!(!ev.contains(&(a, VoiceEventKind::Virtualized)));
    assert_eq!(c.stats().virtual_voices, 1);
    assert_eq!(c.stats().stolen_voices, 0);

    // Non-virtualizable Kill voices cannot borrow reserved capacity.
    let mut management = VoiceManagementConfig::new(2);
    management
        .groups
        .push(VoiceGroupBudget::new(3, 1).with_reserved_real_voices(1));
    let (c, mut r) = managed(1, 2, management);
    c.register_event(
        event_with_samples(&c, "strict", vec![0.2; 32], LoopMode::Loop)
            .with_voice_group(4)
            .with_over_limit(VoicePolicy::Kill),
    )
    .unwrap();
    c.register_event(
        event_with_samples(&c, "reserved2", vec![0.5; 32], LoopMode::Loop).with_voice_group(3),
    )
    .unwrap();
    let rejected = c.play_event("strict").unwrap();
    render(&mut r, 1);
    assert!(events(&c).contains(&(rejected, VoiceEventKind::Rejected)));
    assert_eq!(c.stats().active_voices, 0);
    c.play_event("reserved2").unwrap();
    render(&mut r, 1);
    assert_eq!(c.stats().active_voices, 1);
    assert_eq!(c.stats().virtual_voices, 0);
}

struct MeterEffect {
    bytes: usize,
    resets: Arc<AtomicUsize>,
    processed: Arc<AtomicUsize>,
}

impl AudioEffect for MeterEffect {
    fn name(&self) -> &'static str {
        "meter"
    }
    fn prepare(&mut self, _config: &AudioConfig) {}
    fn process(&mut self, _buffer: &mut AudioBuffer, frames: usize) {
        self.processed.fetch_add(frames, Ordering::Relaxed);
    }
    fn reset(&mut self) {
        self.resets.fetch_add(1, Ordering::Relaxed);
    }
    fn resident_bytes(&self) -> usize {
        self.bytes
    }
}

#[test]
fn effect_memory_budget_and_virtualization_retain_and_reset_effects() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_below_db = -20.0;
    management.realize_above_db = -10.0;
    let config = EngineConfig::new(audio())
        .with_max_voices(1)
        .with_max_effect_memory_bytes(250);
    let (c, mut r) = create_engine_with_voice_management(config, management).unwrap();
    c.register_event(event_with_samples(
        &c,
        "loop",
        vec![0.5; 32],
        LoopMode::Loop,
    ))
    .unwrap();
    let handle = c.play_event("loop").unwrap();
    let resets = Arc::new(AtomicUsize::new(0));
    let processed = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        c.add_voice_effect(
            handle,
            Box::new(MeterEffect {
                bytes: 100,
                resets: resets.clone(),
                processed: processed.clone(),
            }),
        )
        .unwrap();
    }
    assert!(matches!(
        c.add_voice_effect(
            handle,
            Box::new(MeterEffect {
                bytes: 100,
                resets: resets.clone(),
                processed: processed.clone(),
            }),
        ),
        Err(EngineError::CapacityExceeded("voice effect memory"))
    ));
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 200);
    c.set_voice_volume(handle, 0.05).unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 1);
    let calls_before = c.voice_management_diagnostics().dsp_calls;
    render(&mut r, 64);
    assert_eq!(c.voice_management_diagnostics().dsp_calls, calls_before);
    c.set_voice_volume(handle, 1.0).unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 0);
    assert!(resets.load(Ordering::Relaxed) >= 1);
    assert!(c.voice_management_diagnostics().dsp_calls > calls_before);
    c.stop_immediately(handle).unwrap();
    render(&mut r, 1);
    c.maintain();
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 0);
}

#[test]
fn virtualize_fade_delays_park_and_can_be_reversed() {
    let mut management = VoiceManagementConfig::new(2);
    management.virtualize_fade_ms = 5.0;
    management.realize_fade_ms = 5.0;
    let (c, mut r) = managed(1, 2, management);
    c.register_event(event_with_samples(
        &c,
        "fade",
        vec![0.5; 32],
        LoopMode::Loop,
    ))
    .unwrap();
    let handle = c.play_event("fade").unwrap();
    render(&mut r, 16);
    c.virtualize_voice(handle).unwrap();
    let first = render(&mut r, 200);
    assert_eq!(c.stats().virtual_voices, 0);
    assert_eq!(c.stats().active_voices, 1);
    // Fade-out attenuates but keeps the real slot until the envelope finishes.
    assert!(first.last().copied().unwrap_or(0.0).abs() < 0.24);
    c.realize_voice(handle).unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 0);
    assert_eq!(c.voice_management_diagnostics().real_voices, 1);
    c.virtualize_voice(handle).unwrap();
    render(&mut r, 300);
    assert_eq!(c.stats().virtual_voices, 1);
    assert_eq!(c.stats().active_voices, 1);
    let transition = std::iter::from_fn(|| c.poll_voice_event())
        .find(|event| event.handle == handle && event.kind == VoiceEventKind::Virtualized)
        .unwrap();
    assert_eq!(
        transition.transition,
        Some(VoiceTransitionCause::HostControl)
    );
    assert!(transition.sample_position > 0);
}

#[test]
fn reserved_validation_rejects_oversubscription() {
    let mut management = VoiceManagementConfig::new(2);
    management
        .groups
        .push(VoiceGroupBudget::new(1, 1).with_reserved_real_voices(2));
    assert!(matches!(
        create_engine_with_voice_management(EngineConfig::default().with_max_voices(1), management,),
        Err(EngineError::InvalidConfig(_))
    ));
    let mut management = VoiceManagementConfig::new(2);
    management
        .groups
        .push(VoiceGroupBudget::new(1, 1).with_reserved_real_voices(1));
    management
        .groups
        .push(VoiceGroupBudget::new(2, 1).with_reserved_real_voices(1));
    assert!(matches!(
        create_engine_with_voice_management(EngineConfig::default().with_max_voices(1), management,),
        Err(EngineError::InvalidConfig(_))
    ));
}
