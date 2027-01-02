use kokoro_dsp::Gain;
use kokoro_engine::*;
use kokoro_types::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static TRACK: Cell<bool> = const { Cell::new(false) };
    static OPERATIONS: Cell<usize> = const { Cell::new(0) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}
struct CheckedAllocator;
fn count() {
    if TRACK.try_with(Cell::get).unwrap_or(false) {
        OPERATIONS.with(|count| count.set(count.get() + 1));
    }
}
unsafe impl GlobalAlloc for CheckedAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = LARGEST.try_with(|n| n.set(n.get().max(layout.size())));
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        count();
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(pointer, layout, size) }
    }
}
#[global_allocator]
static ALLOCATOR: CheckedAllocator = CheckedAllocator;

fn realtime(call: impl FnOnce()) {
    OPERATIONS.with(|count| count.set(0));
    TRACK.with(|track| track.set(true));
    call();
    TRACK.with(|track| track.set(false));
    assert_eq!(
        OPERATIONS.with(Cell::get),
        0,
        "allocator operation on render thread"
    );
}

#[test]
fn moving_bilinear_hrir_is_allocation_free_and_bounded() {
    moving_hrir(false);
}

#[test]
fn moving_spherical_hrir_is_allocation_free_and_bounded() {
    moving_hrir(true);
}

#[test]
fn four_listener_grouped_fir_and_fractional_motion_are_allocation_free() {
    use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection, Listener, SpatialListener};
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let angles = [[0., -1.], [1., 0.], [0., 1.], [-1., 0.]];
    let views = angles.map(|[x, z]| SpatialListener {
        camera: Listener {
            position: [0.25 * x, 0., 0.25 * z],
            forward: [x, 0., z],
            ..Default::default()
        },
        ..Default::default()
    });
    c.set_listeners(&views).unwrap();
    let mut taps = [[0.; 166]; 4];
    for (i, wave) in taps.iter_mut().enumerate() {
        wave[12 + i * 3] = 0.75;
        wave[59] = 0.125;
        wave[165] = 0.01;
    }
    let points: Vec<_> = angles
        .iter()
        .enumerate()
        .map(|(i, &[x, z])| HrirDirection {
            direction: [x, 0., z],
            left: &taps[i],
            right: &taps[(4 - i) % 4],
        })
        .collect();
    let mut bank = HrirBank::new(48000, &points).unwrap();
    bank.enable_bilinear_interpolation().unwrap();
    c.set_binaural(BinauralMode::Hrir(bank)).unwrap();
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 4096, vec![0.2; 4096]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("motion", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_fades(0., 0.),
    )
    .unwrap();
    let voice = c
        .play_event_with("motion", PlayOptions::new().at_position([0., 0., -1.]))
        .unwrap();
    let mut out = [0.; 2 * 253];
    for i in 0..64 {
        let (x, z) = (i as f32 * 0.11).sin_cos();
        c.set_voice_position(voice, [x, 0., z]).unwrap();
        realtime(|| {
            r.render_interleaved(&mut out);
        });
        assert!(out.iter().all(|y| y.is_finite()));
        assert!(out.iter().any(|y| *y > 0.01));
    }
}

#[test]
fn full_length_fractional_hrir_motion_never_touches_allocator() {
    use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection, MAX_HRIR_TAPS};
    let mut waves = [[0.; MAX_HRIR_TAPS]; 4];
    for (wave, delay) in waves.iter_mut().zip([20, 21, 12, 30]) {
        wave[delay] = 1.;
    }
    let points: Vec<_> = [-15_f32, 15., 120., -120.]
        .into_iter()
        .zip(&waves)
        .map(|(angle, w)| {
            let (x, z) = angle.to_radians().sin_cos();
            HrirDirection {
                direction: [x, 0., -z],
                left: w,
                right: w,
            }
        })
        .collect();
    let mut bank = HrirBank::new(48000, &points).unwrap();
    bank.enable_bilinear_interpolation().unwrap();
    let mode = BinauralMode::Hrir(bank);
    let mut output = [[0.; 2]; MAX_HRIR_TAPS];
    realtime(|| {
        for step in -14..=0 {
            let (x, z) = (step as f32).to_radians().sin_cos();
            output.fill([0.; 2]);
            mode.add_response(48000, [x, 0., -z], 1., &mut output);
        }
    });
    assert!((output[19][0] + 1. / 16.).abs() < 1e-6);
}

fn moving_hrir(spherical: bool) {
    use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection};
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let angles = [[0., 0., -1.], [1., 0., 0.], [0., 0., 1.], [-1., 0., 0.]];
    let points: Vec<_> = [-1., 0., 0.5, 1.]
        .into_iter()
        .flat_map(|y| {
            angles.map(move |direction| HrirDirection {
                direction: [direction[0], y, direction[2]],
                left: if direction[0] > y {
                    &[0., 0., 1.]
                } else {
                    &[1., 0., 0.]
                },
                right: &[0.5, 0., 0.],
            })
        })
        .collect();
    let mut bank = HrirBank::new(48000, &points).unwrap();
    if spherical {
        bank.enable_spherical_interpolation().unwrap();
    } else {
        bank.enable_bilinear_interpolation().unwrap();
    }
    let bytes = bank.resident_bytes() as u64;
    c.set_binaural(BinauralMode::Hrir(bank)).unwrap();
    assert!(c.voice_management_diagnostics().resident_effect_bytes >= bytes);
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 4096, vec![0.5; 4096]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("move", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_fades(0., 0.),
    )
    .unwrap();
    let h = c
        .play_event_with("move", PlayOptions::new().at_position([0.5, 0., -0.5]))
        .unwrap();
    let mut out = [0.; 64];
    realtime(|| {
        r.render_interleaved(&mut out);
    });
    assert_eq!(out[..4], [0., 0.25, 0.5, 0.25]);
    for i in 1..100 {
        let (x, z) = (i as f32 * 0.21).sin_cos();
        c.set_voice_position(h, [0.5 * x, 0.5 * (i as f32 * 0.17).sin(), -0.5 * z])
            .unwrap();
        realtime(|| {
            r.render_interleaved(&mut out);
        });
        for pair in out.as_chunks::<2>().0 {
            assert!((pair[0] - 0.5).abs() < 1e-5);
            assert!((pair[1] - 0.25).abs() < 1e-5);
        }
    }
}

#[test]
fn binaural_bank_switch_filter_tail_and_rebind_never_touch_allocator() {
    use kokoro_spatial::{
        BinauralMode, HrirBank, HrirDirection, MAX_HRIR_TAPS, MAX_LISTENERS, SpatialListener,
    };
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::default().with_max_voices(1),
        VoiceManagementConfig::new(4),
    )
    .unwrap();
    let mut response = [0.; MAX_HRIR_TAPS];
    response[0] = 0.5;
    response[MAX_HRIR_TAPS - 1] = 0.5;
    let external = || {
        BinauralMode::Hrir(
            HrirBank::new(
                48000,
                &[
                    HrirDirection {
                        direction: [1., 0., 0.],
                        left: &response,
                        right: &response,
                    },
                    HrirDirection {
                        direction: [-1., 0., 0.],
                        left: &[0.],
                        right: &[1.],
                    },
                ],
            )
            .unwrap(),
        )
    };
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 1024, vec![0.25; 1024]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("ears", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_below_threshold(VoicePolicy::Virtualize)
            .with_over_limit(VoicePolicy::Virtualize)
            .with_on_realize(RealizePolicy::PlayFromElapsedTime),
    )
    .unwrap();
    let id = c.create_emitter().unwrap();
    c.set_listeners(&[SpatialListener::default(); MAX_LISTENERS])
        .unwrap();
    c.set_emitter_position(id, [1., 0., 0.]).unwrap();
    c.set_emitter_occlusion_filtered(id, 0, Occlusion::default(), Some(1200.))
        .unwrap();
    c.set_binaural(external()).unwrap();
    let h = c
        .play_event_with("ears", PlayOptions::new().on_emitter(id))
        .unwrap();
    realtime(|| r.render_block(64));
    c.set_emitter_position(id, [-1., 0., 0.]).unwrap();
    realtime(|| r.render_block(64));
    c.set_binaural(BinauralMode::Parametric).unwrap();
    realtime(|| r.render_block(64));
    c.virtualize_voice(h).unwrap();
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_emitter_position(id, [1., 0., 0.]).unwrap();
    c.set_binaural(external()).unwrap();
    c.realize_voice(h).unwrap();
    realtime(|| {
        for _ in 0..12 {
            r.render_block(64);
        }
    });
    assert_eq!(c.voice_management_diagnostics().draining_voices, 1);
    realtime(|| r.render_block(512));
    assert_eq!(c.stats().active_voices, 0);
    c.play_event_with("ears", PlayOptions::new().on_emitter(id))
        .unwrap();
    realtime(|| r.render_block(64));
    c.set_binaural(BinauralMode::Off).unwrap();
    realtime(|| r.render_block(256));
    c.maintain();
    assert_eq!(c.voice_management_diagnostics().resident_effect_bytes, 0);
}

#[test]
fn split_screen_motion_occlusion_and_zone_replacement_do_not_touch_allocator() {
    use kokoro_spatial::{
        AttenuationCurve, AttenuationModel, MAX_LISTENERS, ReverbZone, SpatialConfig,
        SpatialListener,
    };
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::default().with_max_voices(1),
        VoiceManagementConfig::new(2),
    )
    .unwrap();
    c.set_playback_diagnostics(true);
    let wet = c.create_bus("wet", None).unwrap();
    c.add_bus_effect(
        wet,
        Box::new(kokoro_dsp::Reverb::new(0.5, 0.4, 1.).with_dry(0.)),
    )
    .unwrap();
    let room = ReverbZone {
        center: [0.; 3],
        inner_radius: 2.,
        outer_radius: 6.,
        send: 1.,
    };
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 64, vec![0.25; 64]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("spatial", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_on_realize(RealizePolicy::PlayFromElapsedTime)
            .with_spatial(SpatialConfig {
                attenuation: AttenuationModel::Curve(
                    AttenuationCurve::new(&[(0.5, 0.25)]).unwrap(),
                ),
                ..Default::default()
            }),
    )
    .unwrap();
    let id = c.create_emitter().unwrap();
    c.set_listeners(&[SpatialListener::default(); MAX_LISTENERS])
        .unwrap();
    c.set_reverb_zones(wet, &[room; MAX_REVERB_ZONES]).unwrap();
    c.set_emitter_motion(id, [4., 0., 0.], [-100., 0., 0.])
        .unwrap();
    c.play_event_with("spatial", PlayOptions::new().on_emitter(id))
        .unwrap();
    realtime(|| r.render_block(64));
    c.set_emitter_directivity(
        id,
        Some(Directivity {
            forward: [-1., 0., 0.],
            inner_degrees: 20.,
            outer_degrees: 90.,
            outer_gain: 0.15,
        }),
    )
    .unwrap();
    c.set_emitter_air_absorption(id, [0.01, 0.1, 0.5]).unwrap();
    let layers = [[0.9, 0.6, 0.2], [1., 0.5, 0.5]];
    let solved = kokoro_spatial::rooms::AcousticSolution::solve(
        &[],
        &[],
        &[&layers, &layers, &layers, &layers, &[]],
        0,
        [0.; 3],
        0,
        [4., 0., 0.],
    )
    .unwrap();
    let measurement = kokoro_engine::Propagation::from_solution(c.sample_position(), 17, &solved);
    assert_eq!(measurement.blocked, 0.8);
    assert_eq!(measurement.transmission, [0.9, 0.3, 0.1]);
    c.set_emitter_propagation(id, 0, measurement).unwrap();
    realtime(|| r.render_block(64));
    for amount in [1., 0.] {
        for slot in 0..MAX_LISTENERS {
            c.set_emitter_occlusion(
                id,
                slot,
                Occlusion {
                    sample_frame: c.sample_position(),
                    amount,
                },
            )
            .unwrap();
        }
        c.set_emitter_positions([(id, [-3., 0., 0.])]).unwrap();
        c.set_reverb_zones(wet, &[room]).unwrap();
        realtime(|| {
            for _ in 0..5 {
                r.render_block(64);
            }
        });
        assert_eq!(c.stats().virtual_voices, u32::from(amount > 0.));
        c.maintain();
    }
    c.destroy_emitter(id).unwrap();
    c.set_reverb_zones(wet, &[]).unwrap();
    c.stop_all_with_fade(0.).unwrap();
    realtime(|| r.render_block(64));
}

#[test]
fn stalled_diagnostics_consumer_does_not_delay_pcm_terminal_state_or_reclamation() {
    let (c, mut r) = create_engine(
        EngineConfig::default()
            .with_max_voices(1)
            .with_max_commands(4),
    )
    .unwrap();
    c.set_playback_diagnostics(true);
    let actor = c.create_audio_object().unwrap();
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![0.25; 32]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("step", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    for i in 0..80 {
        c.set_bus_mute(BusId::MASTER, i % 2 == 0).unwrap();
        let ticket = c.post_event("step", actor, Default::default()).unwrap();
        let mut pcm = [0.; 128];
        realtime(|| {
            r.render_interleaved(&mut pcm);
        });
        assert_eq!(pcm[0], if i % 2 == 0 { 0. } else { 0.25 });
        assert_eq!(ticket.state(), InstanceState::Finished);
        assert_eq!(c.instance_state(ticket.id), Some(InstanceState::Finished));
        c.maintain();
    }
    assert!(c.stats().dropped_notifications > 0);
    assert_eq!(c.stats().active_voices, 0);
    assert_eq!(c.sample_position(), 80 * 64);
    assert!(c.unregister_event("step"));
    drop(c.unload_asset(id));
    assert_eq!(c.memory_usage_bytes(), 0);
}

#[test]
fn managed_stream_restore_seek_and_cancellation_do_not_touch_allocator() {
    use std::time::{Duration, Instant};
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::default().with_max_voices(1),
        VoiceManagementConfig::new(2),
    )
    .unwrap();
    c.configure_streams_with_bandwidth(1, 4_800_000).unwrap();
    c.set_playback_diagnostics(true);
    let id = c
        .load_asset_bytes_streaming("tone", kokoro_testdata::TONE_WAV, Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let h = c.play_event("tone").unwrap();
    realtime(|| r.render_block(64));
    c.set_voice_volume(h, 0.).unwrap();
    realtime(|| {
        for _ in 0..10 {
            r.render_block(64);
        }
    });
    assert_eq!(c.stats().virtual_voices, 1);
    c.set_voice_volume(h, 1.).unwrap();
    realtime(|| r.render_block(64));
    for cancel in [false, true] {
        let deadline = Instant::now() + Duration::from_secs(3);
        while c.stats().pending_commands == 0 {
            c.maintain();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        if cancel {
            c.stop(h).unwrap();
        }
        realtime(|| r.render_block(64));
        if !cancel {
            assert_eq!(c.stats().virtual_voices, 0);
            c.seek_voice(h, 0.).unwrap();
            realtime(|| r.render_block(64));
        }
    }
    assert_eq!(c.stats().active_voices, 0);
    let edges: Vec<_> = std::iter::from_fn(|| c.poll_voice_trace())
        .map(|t| t.event.kind)
        .filter(|k| {
            matches!(
                k,
                VoiceEventKind::StreamWaiting | VoiceEventKind::StreamReady
            )
        })
        .collect();
    assert_eq!(
        edges,
        [
            VoiceEventKind::StreamWaiting,
            VoiceEventKind::StreamReady,
            VoiceEventKind::StreamWaiting
        ]
    );
    c.maintain();
}

#[test]
fn pcm_virtualization_and_recovery_do_not_touch_allocator() {
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::default().with_max_voices(1),
        VoiceManagementConfig {
            max_logical_voices: 2,
            ..VoiceManagementConfig::new(2)
        },
    )
    .unwrap();
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 3, vec![0.25; 3]), 48000)
        .unwrap();
    for (name, mode) in [("loop", LoopMode::Loop), ("hit", LoopMode::Once)] {
        c.register_event(
            EventDefinition::new(name, BusId::MASTER)
                .with_loop_mode(mode)
                .with_priority(if mode == LoopMode::Once { 200 } else { 10 })
                .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
        )
        .unwrap();
    }
    c.play_event("loop").unwrap();
    c.schedule_event("hit", 2).unwrap();
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().total_plays, 2);
    assert_eq!(c.stats().stolen_voices, 0);
}

#[test]
fn radius_movement_and_virtual_control_do_not_touch_allocator() {
    let mut management = VoiceManagementConfig::new(3);
    management
        .groups
        .push(VoiceGroupBudget::new(7, 3).with_max_within_radius(10.0, 1));
    let audio = AudioConfig {
        channels: 1,
        max_block_size: 64,
        ..Default::default()
    };
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::new(audio).with_max_voices(2),
        management,
    )
    .unwrap();
    let emitter = c.create_emitter().unwrap();
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![0.25; 32]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("spatial", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_voice_group(7)
            .with_spatial(kokoro_spatial::SpatialConfig {
                min_distance: 1.0,
                max_distance: 1000.0,
                attenuation: kokoro_spatial::AttenuationModel::None,
                gain: 1.0,
            }),
    )
    .unwrap();
    let other = c
        .play_event_with(
            "spatial",
            PlayOptions::new()
                .at_position([0.0, 0.0, 0.0])
                .with_priority(100),
        )
        .unwrap();
    let moved = c
        .play_event_with(
            "spatial",
            PlayOptions::new().on_emitter(emitter).with_priority(50),
        )
        .unwrap();
    c.set_emitter_position(emitter, [0.0, 0.0, -100.0]).unwrap();
    realtime(|| r.render_block(64));
    c.set_emitter_position(emitter, [0.0, 0.0, -5.0]).unwrap();
    realtime(|| r.render_block(64));
    assert_eq!(c.voice_management_diagnostics().virtual_voices, 1);
    realtime(|| r.render_block(64));
    c.set_voice_virtual(moved, true).unwrap();
    realtime(|| r.render_block(64));
    c.virtualize_voice(other).unwrap();
    realtime(|| r.render_block(64));
    c.realize_voice(moved).unwrap();
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().stolen_voices, 0);
    c.stop_all_with_fade(0.0).unwrap();
    realtime(|| r.render_block(64));
}

#[test]
fn large_restore_sort_does_not_touch_allocator() {
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::default().with_max_voices(4),
        VoiceManagementConfig::new(128),
    )
    .unwrap();
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 16, vec![0.25; 16]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("loop", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    for _ in 0..128 {
        c.play_event("loop").unwrap();
    }
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().active_voices, 128);
    assert_eq!(c.stats().virtual_voices, 124);
    realtime(|| r.render_block(64));
    c.stop_all_with_fade(0.0).unwrap();
    realtime(|| r.render_block(64));
}

#[path = "common/lag.rs"]
mod lag;

#[test]
fn compensated_mix_replans_and_runtime_pitch_quality_do_not_touch_allocator() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(2)).unwrap();
    let group = c.create_bus("group", None).unwrap();
    c.set_bus_latency_compensation(group, 256).unwrap();
    let slow = c.create_bus("slow", Some(group)).unwrap();
    let fast = c.create_bus("fast", Some(group)).unwrap();
    c.add_bus_effect(slow, lag::lag(61)).unwrap();
    c.set_bus_send(fast, group, 0.25).unwrap();
    c.save_snapshot("base").unwrap();
    for (name, mode) in [
        ("pcm", LoadMode::DecompressOnLoad),
        ("stream", LoadMode::Streaming),
    ] {
        let asset = c
            .load_asset_bytes_with_mode(name, kokoro_testdata::STEREO_WAV, Some("wav"), mode)
            .unwrap();
        c.register_event(
            EventDefinition::new(name, fast)
                .with_pitch(1.333)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
        )
        .unwrap();
        c.play_event(name).unwrap();
    }
    realtime(|| r.render_block(64));
    for quality in [
        ResamplingQuality::High,
        ResamplingQuality::Linear,
        ResamplingQuality::Balanced,
    ] {
        c.set_resampling_quality(quality).unwrap();
        c.set_bus_effect_bypass(slow, 0, true, 1.).unwrap();
        c.apply_snapshot("base").unwrap();
        realtime(|| r.render_block(128));
        c.set_bus_effect_bypass(slow, 0, false, 2.).unwrap();
        c.remove_bus_send(fast, group).unwrap();
        realtime(|| r.render_block(128));
        c.maintain();
    }
    c.set_bus_latency_compensation(group, 0).unwrap();
    realtime(|| r.render_block(128));
    assert_eq!(c.stats().stream_underruns, 0);
    c.maintain();
}

#[test]
fn bus_creation_snapshots_and_garbage_backpressure_never_touch_allocator() {
    let config = EngineConfig {
        max_commands: 8,
        max_voices: 4,
        max_effects_per_voice: 32,
        ..EngineConfig::default()
    };
    let (control, mut renderer) = create_engine(config).unwrap();
    control.create_bus("bus", None).unwrap();
    let asset = control
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 1, vec![0.5]), 48_000)
        .unwrap();
    control
        .register_event(
            EventDefinition::new("loop", BusId::MASTER)
                .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
                .with_loop_mode(LoopMode::Loop),
        )
        .unwrap();
    let mut out = [0.0; 64];
    realtime(|| {
        renderer.render_interleaved(&mut out);
    });
    for _ in 0..4 {
        let voice = control.play_event("loop").unwrap();
        realtime(|| {
            renderer.render_interleaved(&mut out);
        });
        for _ in 0..32 {
            control
                .add_voice_effect(voice, Box::new(Gain::new(1.0)))
                .unwrap();
            realtime(|| {
                renderer.render_interleaved(&mut out);
            });
        }
    }
    control.stop_all_with_fade(0.0).unwrap();
    realtime(|| {
        renderer.render_interleaved(&mut out);
    });
    // Intentionally withhold maintenance until the return ring experiences pressure.
    for _ in 0..2000 {
        let _ = control.play_event("loop");
        realtime(|| {
            renderer.render_interleaved(&mut out);
        });
    }
    for _ in 0..64 {
        control.maintain();
        realtime(|| {
            renderer.render_interleaved(&mut out);
        });
    }
    control.save_snapshot("snapshot").unwrap();
    control.apply_snapshot("snapshot").unwrap();
    realtime(|| {
        renderer.render_interleaved(&mut out);
    });
}

#[test]
fn bus_automation_and_route_swaps_retire_off_thread_under_pressure() {
    use BusParameterTarget::*;
    use kokoro_dsp::Biquad;
    let (c, mut r) = create_engine(
        EngineConfig::default()
            .with_max_voices(1)
            .with_max_commands(16),
    )
    .unwrap();
    let bus = c.create_bus("dry", None).unwrap();
    let target = c.create_bus("wet", None).unwrap();
    c.add_bus_effect(bus, Box::new(Biquad::low_pass(8000., 0.7)))
        .unwrap();
    c.add_bus_effect(bus, Box::new(Biquad::high_pass(100., 1.)))
        .unwrap();
    c.set_bus_send(bus, target, 0.).unwrap();
    c.save_snapshot("base").unwrap();
    let edge = SendGain {
        source: bus,
        target,
    };
    let bindings = [
        (Volume { bus }, 0.5),
        (FilterFrequency { bus, index: 0 }, 800.),
        (FilterQ { bus, index: 0 }, 2.),
        (FilterFrequency { bus, index: 1 }, 20.),
        (FilterQ { bus, index: 1 }, 0.5),
        (edge, 0.75),
    ]
    .map(|(dest, end)| {
        BusParameterMapping::new("depth", dest, 0., 1., end, end * 2.)
            .with_curve(ParameterCurve::Logarithmic)
            .with_smoothing_ms(3.)
    });
    c.set_parameter("depth", 1.).unwrap();
    c.bind_bus_parameters(&bindings).unwrap();
    c.set_bus_effect_bypass(bus, 0, true, 2.).unwrap();
    realtime(|| r.render_block(111));
    c.set_bus_effect_bypass(bus, 0, false, 1.).unwrap();
    let mut stalled = false;
    for i in 0..100 {
        if c.set_parameter("depth", (i % 2) as f32).is_err() || c.apply_snapshot("base").is_err() {
            stalled = true;
            break;
        }
        realtime(|| r.render_block(17));
    }
    assert!(stalled);
    c.maintain();
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().pending_commands, 0);
    c.clear_parameter("depth").unwrap();
    c.replace_bus_sends(&[BusSendState {
        source: target,
        target: bus,
        gain: 1.,
    }])
    .unwrap();
    c.unbind_bus_parameter("depth", edge).unwrap();
    realtime(|| r.render_block(257));
    c.maintain();
}

#[test]
fn batched_poses_mix_and_scheduled_instances_retire_off_thread() {
    let (c, mut r) = create_engine(EngineConfig::default()).unwrap();
    let actor = c.create_audio_object().unwrap();
    let emitter = c.create_emitter().unwrap();
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 100, vec![0.5; 100]),
            48000,
        )
        .unwrap();
    c.set_selector("Gameplay", "Combat").unwrap();
    c.set_object_selector(actor, "Surface", "Stone").unwrap();
    c.register_event(
        EventDefinition::new("cue", BusId::MASTER)
            .with_clip(
                ClipDefinition::new(c.asset(id).unwrap())
                    .with_selector("Surface", "Wood")
                    .with_global_selector("Gameplay", "Combat"),
            )
            .with_parameter_mapping(ParameterMapping::new(
                "p",
                VoiceParameterTarget::Gain,
                0.,
                1.,
                0.,
                1.,
            )),
    )
    .unwrap();
    let a = c.create_bus("source", None).unwrap();
    let b = c.create_bus("return", None).unwrap();
    c.set_bus_send(a, b, 1.).unwrap();
    c.set_sidechain(
        b,
        Some(kokoro_engine::Sidechain {
            source: a,
            detector: kokoro_engine::Detector::Rms { window_ms: 10. },
            dynamics: kokoro_engine::Dynamics::Compress { ratio: 3. },
            threshold_db: -12.,
            attack_ms: 5.,
            hold_ms: 10.,
            release_ms: 80.,
        }),
    )
    .unwrap();
    c.set_emitter_positions([(emitter, [0.; 3]), (emitter, [1.; 3])])
        .unwrap();
    c.push_mix_layer(&[(a, -6.), (b, -3.)], 5.).unwrap();
    for at in (1..=100).rev() {
        c.schedule_instance(
            "cue",
            actor,
            EventParameters::default()
                .with_selector("Surface", "Wood")
                .with_parameter("p", 0.75)
                .with_options(PlayOptions::new().on_emitter(emitter)),
            at,
            LatePolicy::Skip,
        )
        .unwrap();
    }
    c.clear_selector("Gameplay").unwrap();
    c.set_parameters(
        kokoro_engine::ParameterScope::Event(c.event_id("cue").unwrap()),
        &[("p", Some(0.1))],
    )
    .unwrap();
    c.set_object_parameter(actor, "p", 0.5).unwrap();
    c.tick_logic();
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().scheduled_voices, 37);
    c.tick_logic();
    c.destroy_audio_object(actor).unwrap();
    realtime(|| r.render_block(64));
    assert_eq!(c.stats().active_voices, 0);
    c.maintain();
}

#[test]
fn rejected_load_never_copies_the_payload() {
    let (c, _r) = create_engine(EngineConfig::default()).unwrap();
    c.set_memory_budget(Some(1));
    let bytes = vec![0; 1024 * 1024];
    LARGEST.with(|n| n.set(0));
    assert!(c.load_asset_bytes_async("large", &bytes, None).is_err());
    assert!(LARGEST.with(Cell::get) < bytes.len());
    c.set_memory_budget(None);
    let fixture = kokoro_testdata::TONE_WAV;
    for i in 0..16 {
        c.load_asset_bytes_async(&format!("file{i}"), fixture, Some("wav"))
            .unwrap();
    }
    LARGEST.with(|n| n.set(0));
    assert!(matches!(
        c.load_asset_bytes_async("large", &bytes, None),
        Err(EngineError::CapacityExceeded(_))
    ));
    assert!(LARGEST.with(Cell::get) < bytes.len());
}

#[test]
fn emitter_churn_and_layer_releases_do_not_allocate_during_fast_playback() {
    let cfg = EngineConfig {
        max_emitters: 8,
        max_voices: 8,
        ..EngineConfig::default()
    };
    let (c, mut r) =
        create_engine_with_voice_management(cfg, VoiceManagementConfig::new(16)).unwrap();
    let id = c
        .load_asset_bytes_streaming("tone", kokoro_testdata::TONE_WAV, Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("tone", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_priority(255)
            .with_pitch(2.),
    )
    .unwrap();
    let actor = c.create_audio_object().unwrap();
    let mut emitters: Vec<_> = (0..8).map(|_| c.create_emitter().unwrap()).collect();
    for &emitter in emitters.iter().rev() {
        c.set_emitter_position(emitter, [0.; 3]).unwrap();
    }
    let handle = c
        .play_event_with("tone", PlayOptions::new().on_emitter(emitters[0]))
        .unwrap();
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 128, vec![0.1; 128]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("amb", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_pitch(1.5),
    )
    .unwrap();
    for _ in 0..12 {
        c.post_event("amb", actor, Default::default()).unwrap();
    }
    for i in 0..16 {
        let j = i % emitters.len();
        c.destroy_emitter(emitters[j]).unwrap();
        emitters[j] = c.create_emitter().unwrap();
        c.set_emitter_position(emitters[j], [1., 0., 0.]).unwrap();
        let id = c.push_mix_layer(&[(BusId::MASTER, -3.)], 2.).unwrap();
        c.tick_logic();
        realtime(|| r.render_block(32));
        c.pop_mix_layer(id, 0.5).unwrap();
        realtime(|| r.render_block(32));
        c.maintain();
    }
    let transitions: Vec<_> = std::iter::from_fn(|| c.poll_voice_trace())
        .filter(|t| t.event.handle == handle)
        .map(|t| t.event.kind)
        .collect();
    assert_eq!(transitions, [VoiceEventKind::Started]);
    assert_eq!(c.stats().stream_underruns, 0);
    c.stop_all_with_fade(0.).unwrap();
    realtime(|| r.render_block(32));
    assert_eq!(c.stats().active_voices, 0);
}

#[test]
fn streaming_seek_and_emitter_retirement_are_allocator_free() {
    let (c, mut r) = create_engine(EngineConfig::default()).unwrap();
    let emitter = c.create_emitter().unwrap();
    c.set_emitter_position(emitter, [0.0; 3]).unwrap();
    let id = c
        .load_asset_bytes_streaming("music", kokoro_testdata::TONE_WAV, Some("wav"))
        .unwrap();
    c.register_event(
        EventDefinition::new("music", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    let voice = c
        .play_event_with("music", PlayOptions::new().on_emitter(emitter))
        .unwrap();
    realtime(|| r.render_block(64));
    c.pause(voice).unwrap();
    realtime(|| r.render_block(64));
    c.seek_voice(voice, 0.2).unwrap();
    c.destroy_emitter(emitter).unwrap();
    realtime(|| r.render_block(64));
    c.resume(voice).unwrap();
    realtime(|| r.render_block(64));
    c.stop_immediately(voice).unwrap();
    realtime(|| r.render_block(64));
    c.maintain();
}

#[test]
fn wide_ring_treble_correction_is_additive_and_allocation_free() {
    use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection, MAX_HRIR_TAPS};
    let mut pulse = [0.; MAX_HRIR_TAPS];
    pulse[32] = 1.;
    let mut loud = pulse;
    loud[32] = 4.;
    let mut points = Vec::new();
    for el in [-30_f32, -10., 10., 30.] {
        let (y, r) = el.to_radians().sin_cos();
        for (x, z) in [(0., -r), (r, 0.), (0., r), (-r, 0.)] {
            points.push(HrirDirection {
                direction: [x, y, z],
                left: if el.abs() == 10. { &loud } else { &pulse },
                right: &pulse,
            });
        }
    }
    let mut bank = HrirBank::new(48000, &points).unwrap();
    bank.enable_bilinear_interpolation().unwrap();
    let mode = BinauralMode::Hrir(bank);
    let mut dst = [[0.; 2]; MAX_HRIR_TAPS];
    dst[28][1] = 1.;
    realtime(|| {
        mode.add_response(48000, [0., 0., -1.], 1., &mut dst);
    });
    // The right ear is attenuated by 3 dB at 6 kHz. Existing taps stay intact.
    let w = (1. - 10_f32.powf(-3. / 20.)) / 4.;
    assert!((dst[28][1] - 1. - w).abs() < 1e-6);
    assert!((dst[36][1] - w).abs() < 1e-6);
    assert!((dst[32][1] - (1. - 2. * w)).abs() < 1e-6);
    assert_eq!(dst[32][0], 4.);
    assert!((dst.iter().map(|t| t[1]).sum::<f32>() - 2.).abs() < 1e-6);
}

#[test]
fn priority_overflow_and_recovery_are_allocation_free() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(3)).unwrap();
    c.set_binaural_with_voice_limit(kokoro_spatial::BinauralMode::Parametric, 32768, 1)
        .unwrap();
    let asset = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 4096, vec![0.1; 4096]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("cap", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
    )
    .unwrap();
    let mut out = [0.; 1024];
    for i in 1..=3 {
        let h = c
            .play_event_with(
                "cap",
                PlayOptions::new()
                    .at_position([1., 0., 0.])
                    .with_priority(i),
            )
            .unwrap();
        realtime(|| {
            r.render_interleaved(&mut out);
        });
        if i == 3 {
            c.stop(h).unwrap();
            realtime(|| {
                r.render_interleaved(&mut out);
            });
        }
    }
}

#[test]
fn adaptive_motion_and_window_updates_do_not_touch_allocator() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(4)).unwrap();
    c.set_adaptive_binaural(kokoro_spatial::BinauralMode::Parametric, 32768, 1, 3, 50)
        .unwrap();
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 64, vec![0.1; 64]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("adaptive", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let voices: [VoiceHandle; 4] = std::array::from_fn(|i| {
        c.play_event_with(
            "adaptive",
            PlayOptions::new()
                .at_position([1., 0., 0.])
                .with_priority(i as u8),
        )
        .unwrap()
    });
    let mut out = [0.; 512];
    for i in 0..120 {
        let (x, z) = (i as f32 * 0.1).sin_cos();
        for &h in &voices {
            c.set_voice_position(h, [x, 0., z]).unwrap();
        }
        realtime(|| {
            r.render_interleaved(&mut out);
        });
        let stats = c.binaural_stats();
        assert_eq!(stats.target_percent, 50);
        assert!((1..=3).contains(&stats.voice_limit));
        c.maintain();
    }
}

#[test]
fn live_spatial_profile_overrides_and_recovery_do_not_touch_allocator() {
    use SpatialProfile::*;
    use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection};
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(2)).unwrap();
    let ir = [0.001; 166];
    let bank = HrirBank::new(
        48000,
        &[HrirDirection {
            direction: [0., 0., -1.],
            left: &ir,
            right: &ir,
        }],
    )
    .unwrap();
    c.set_adaptive_binaural(BinauralMode::Hrir(bank), 32768, 1, 1, 60)
        .unwrap();
    let asset = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 64, vec![0.25; 64]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("select", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop)
            .with_spatial_profile(HrtfLow),
    )
    .unwrap();
    let options = PlayOptions::new().at_position([1., 0., 0.]);
    c.play_event_with("select", options.with_priority(1))
        .unwrap();
    let voice = c
        .play_event_with("select", options.with_priority(200))
        .unwrap();
    for i in 0..64 {
        let profile = [
            Some(Pan),
            Some(Parametric),
            Some(HrtfHigh),
            Some(HrtfMedium),
            Some(HrtfLow),
            Some(Auto),
            None,
        ][i % 7];
        c.set_voice_spatial_profile(voice, profile).unwrap();
        c.set_voice_position(voice, [(i as f32).sin(), 0., -1.])
            .unwrap();
        realtime(|| r.render_block(64));
    }
    assert_eq!(
        c.voice_management_diagnostics().source_frames_read,
        64 * 64 * 2
    );
}

#[test]
fn eight_band_eq_retarget_and_snapshot_are_allocation_free() {
    use kokoro_dsp::{EqBand, EqKind, ParametricEq};
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let band = EqBand {
        kind: EqKind::Peak,
        frequency: 1000.,
        q: 1.,
        gain_db: -2.,
    };
    let idx = c
        .add_bus_effect_with_id(
            BusId::MASTER,
            Box::new(ParametricEq::new(&[band; 8]).unwrap()),
        )
        .unwrap();
    c.save_snapshot("eq").unwrap();
    for i in 0..20 {
        c.set_bus_effect_param_at(BusId::MASTER, idx, "b8.frequency", 200. + 100. * i as f32)
            .unwrap();
        realtime(|| r.render_block(63));
    }
    c.apply_snapshot("eq").unwrap();
    realtime(|| r.render_block(512));
}

#[test]
fn weighted_layers_and_delayed_bypass_retire_off_thread() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let m = BusId::MASTER;
    c.set_bus_latency_compensation(m, 96).unwrap();
    c.add_bus_effect(m, Box::new(kokoro_dsp::Limiter::with_lookahead(0.5, 96)))
        .unwrap();
    c.save_snapshot("a").unwrap();
    let mut ids = vec![];
    for i in (0..32).rev() {
        ids.push(c.push_snapshot("a", i, 0.7, 5.).unwrap());
    }
    realtime(|| r.render_block(63));
    for id in ids {
        c.pop_mix_layer(id, 3.).unwrap();
    }
    c.set_bus_effect_bypass(m, 0, true, 3.).unwrap();
    realtime(|| r.render_block(512));
}

#[test]
fn room_plan_replacement_and_fdn_use_no_callback_heap() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let bus = c.create_bus("room", None).unwrap();
    c.add_bus_effect(
        bus,
        Box::new(kokoro_dsp::RoomReverb::new(7., 1.5, 0.6, 0.8, 0.5).unwrap()),
    )
    .unwrap();
    let zone = kokoro_engine::EnvironmentZone {
        bus,
        center: [0.; 3],
        extent: [2.; 3],
        priority: 0,
        blend: 1.,
        send: 1.,
    };
    let asset = c
        .register_asset_buffer(
            None,
            kokoro_types::AudioBuffer::from_planar(1, 64, vec![0.25; 64]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("x", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(asset).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    c.play_event_with("x", PlayOptions::new().at_position([0., 0., -1.]))
        .unwrap();
    for i in 0..24 {
        if i % 2 == 0 {
            c.set_environments(&[zone; 8]).unwrap();
        } else {
            c.set_environments(&[]).unwrap();
        }
        realtime(|| r.render_block(256));
        c.maintain();
    }
}

#[test]
fn convolution_partitions_and_bypass_do_not_touch_allocator() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    c.set_bus_latency_compensation(BusId::MASTER, kokoro_dsp::CONVOLUTION_LATENCY)
        .unwrap();
    let slot = c
        .add_convolution_reverb(BusId::MASTER, &vec![0.001; 12002], 2, 48000)
        .unwrap();
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 1, vec![1.]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("tap", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    c.play_event("tap").unwrap();
    for i in 0..60 {
        if i == 1 || i == 8 {
            c.set_bus_effect_bypass(BusId::MASTER, slot, i == 1, 5.)
                .unwrap();
        }
        realtime(|| r.render_block(127));
    }
}

#[test]
fn motion_tracking_does_not_allocate_in_the_callback() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let id = c
        .register_asset_buffer(
            None,
            AudioBuffer::from_planar(1, 256, vec![0.25; 256]),
            48000,
        )
        .unwrap();
    c.register_event(
        EventDefinition::new("probe", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let h = c
        .play_event_with("probe", PlayOptions::new().at_position([1., 0., 0.]))
        .unwrap();
    c.probe_motion(Some(h)).unwrap();
    for i in 0..16 {
        c.set_listener_motion(
            kokoro_spatial::Listener::at([i as f32 * 0.1, 0., 0.]),
            [10., 0., 0.],
        )
        .unwrap();
        realtime(|| r.render_block(128));
        assert_eq!(c.motion_sample().unwrap().voice, h);
    }
    c.probe_motion(None).unwrap();
    realtime(|| r.render_block(128));
}

#[test]
fn true_peak_detection_and_bypass_do_not_touch_allocator() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let bus = BusId::MASTER;
    c.set_bus_latency_compensation(bus, 240).unwrap();
    let slot = c
        .add_bus_effect_with_id(
            bus,
            Box::new(kokoro_dsp::TruePeakLimiter::new(0.5, 240).unwrap()),
        )
        .unwrap();
    let pcm = AudioBuffer::from_planar(
        2,
        4096,
        (0..8192)
            .map(|i| if i % 4 < 2 { 0.48 } else { -0.48 })
            .collect(),
    );
    let id = c.register_asset_buffer(None, pcm, 48000).unwrap();
    c.register_event(
        EventDefinition::new("hot", bus).with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    c.play_event("hot").unwrap();
    for bypass in [false, true, false] {
        c.set_bus_effect_bypass(bus, slot, bypass, 1.).unwrap();
        realtime(|| {
            r.render_block(257);
            r.render_block(257);
        });
        let peak = c.master_levels().1;
        assert!(
            if bypass {
                peak > 0.6
            } else {
                (0.45..=0.5).contains(&peak)
            },
            "{peak}"
        );
    }
}

#[test]
fn diagnostics_modes_preserve_pcm_scheduling_and_retirement_without_allocator_traffic() {
    let mut baseline = None;
    for mode in 0..4 {
        let config = EngineConfig {
            log_filter: LogFilter::new([0, 2, 5, 5][mode], LogFilter::ALL).unwrap(),
            ..EngineConfig::default()
                .with_max_voices(1)
                .with_max_commands(8)
        };
        let (c, mut r) = create_engine(config).unwrap();
        let errors = r.device_errors();
        let asset = c
            .register_asset_buffer(None, AudioBuffer::from_planar(1, 48, vec![0.25; 48]), 48000)
            .unwrap();
        c.register_event(
            EventDefinition::new("clip", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
        )
        .unwrap();
        let actor = c.create_audio_object().unwrap();
        c.set_playback_diagnostics(mode >= 2);
        let reader = (mode >= 2).then(|| c.subscribe_trace(4).unwrap());
        let mut pcm = vec![0.; 128 * 32];
        let mut outcomes = Vec::new();
        for (block, out) in pcm.as_chunks_mut::<128>().0.iter_mut().enumerate() {
            c.set_bus_mute(BusId::MASTER, block % 2 == 1).unwrap();
            let frame = c.sample_position() + 7;
            let ticket = c
                .schedule_instance("clip", actor, Default::default(), frame, LatePolicy::Skip)
                .unwrap();
            realtime(|| {
                errors.report();
                r.render_interleaved(out);
            });
            c.maintain();
            assert_eq!(ticket.state(), InstanceState::Finished);
            let game: Vec<_> = std::iter::from_fn(|| c.poll_voice_trace()).collect();
            let start = game
                .iter()
                .find(|t| t.event.kind == VoiceEventKind::Started)
                .unwrap();
            assert_eq!(start.requested_sample, Some(frame));
            assert_eq!(start.event.sample_position, frame);
            outcomes.push((frame, start.event.sample_position, ticket.state()));
            if mode == 2 {
                assert_eq!(c.read_trace(reader.unwrap(), 8).unwrap(), game);
            }
            if mode != 3 {
                let _ = c.read_logs(8);
            }
        }
        if mode == 3 {
            assert!(c.trace_stats(reader.unwrap()).unwrap().dropped > 0);
        }
        assert_eq!(c.stats().active_voices, 0);
        assert_eq!(c.diagnostic_stats().dropped_notifications, 0);
        assert_eq!(c.trace_stats(0).unwrap().dropped, 0);
        assert!(pcm.iter().any(|&x| x != 0.));
        let result = (pcm, outcomes, c.stats().completed_voices);
        if let Some(expected) = &baseline {
            assert_eq!(&result, expected);
        } else {
            baseline = Some(result);
        }
    }
}

#[test]
fn music_group_reservation_retry_crossfade_and_retirement_are_realtime_safe() {
    let (c, mut r) = create_engine_with_voice_management(
        EngineConfig::default().with_max_voices(4),
        VoiceManagementConfig::new(8),
    )
    .unwrap();
    let o = c.create_audio_object().unwrap();
    let id = c
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 32, vec![0.1; 32]), 48000)
        .unwrap();
    c.register_event(
        EventDefinition::new("A", BusId::MASTER)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap()))
            .with_loop_mode(LoopMode::Loop),
    )
    .unwrap();
    let map = TempoMap::new(
        48000,
        0,
        &[TempoPoint {
            beat: 0,
            bpm: 28800.,
            beats_per_bar: 4,
        }],
    )
    .unwrap();
    let cue = |at| MusicCue {
        role: MusicRole::Segment {
            crossfade_frames: 10,
        },
        at,
        grid: Quantization::Beat,
        retries: 2,
        tracks: vec![
            MusicTrack::new("A"),
            MusicTrack {
                event: "A".into(),
                gain: 1.,
                blend: Some(Blend {
                    parameter: "mix".into(),
                    silent_at: 0.,
                    full_at: 1.,
                }),
            },
        ],
    };
    c.set_playback_diagnostics(true);
    let _stalled = c.subscribe_trace(1).unwrap();
    for _ in 0..32 {
        let now = c.sample_position();
        let a = c.post_music(o, map.clone(), cue(now)).unwrap();
        let b = c.schedule_music(a.parent, cue(now + 200)).unwrap();
        let reject = c.schedule_music(a.parent, cue(now + 300)).unwrap();
        c.pause(a.children[1].voice).unwrap();
        realtime(|| r.render_block(1));
        c.resume(a.children[1].voice).unwrap();
        c.set_instance_parameter(a.parent, "mix", 0.5).unwrap();
        realtime(|| r.render_block(299));
        assert!(
            reject
                .children
                .iter()
                .all(|t| t.state() == InstanceState::Rejected)
        );
        assert!(
            b.children
                .iter()
                .all(|t| t.state() == InstanceState::Playing)
        );
        let pending = c.schedule_music(a.parent, cue(now + 600)).unwrap();
        c.stop_instance(a.parent).unwrap();
        realtime(|| r.render_block(300));
        assert!(
            pending
                .children
                .iter()
                .all(|t| t.state() == InstanceState::Cancelled)
        );
        c.maintain();
    }
}
