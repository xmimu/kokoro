use kokoro_engine::{
    ClipDefinition, EngineConfig, EventDefinition, LoopMode, SelectionMode, create_engine,
};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

#[test]
fn loads_wav_fixture_through_asset_manager_and_plays() {
    let audio = AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 256,
    };
    let (control, mut renderer) = create_engine(EngineConfig::new(audio)).unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.wav"
    );
    let asset_id = control.load_asset_file(fixture).unwrap();
    let asset = control.asset(asset_id).unwrap();
    assert_eq!(asset.metadata.original_sample_rate, 44_100);
    assert_eq!(asset.metadata.sample_rate, 48_000);
    assert_eq!(asset.frames(), 48_000);

    control
        .register_event(
            EventDefinition::new("SFX.Tone", BusId::MASTER)
                .with_clip(ClipDefinition::new(asset))
                .with_selection(SelectionMode::Single)
                .with_loop_mode(LoopMode::Once),
        )
        .unwrap();
    control.play_event("SFX.Tone").unwrap();

    let mut out = AudioBuffer::new(2, 9_600);
    renderer.render_planar(&mut out);
    assert!(out.peak() > 0.4);
    assert!(control.stats().total_plays == 1);
    // The source is mono, center panned without spatialization, so both
    // channels are identical.
    assert_eq!(out.channel(0), out.channel(1));
}

#[test]
fn unregisters_event_while_playing_safely() {
    let (control, mut renderer) = create_engine(EngineConfig::new(AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 128,
    }))
    .unwrap();
    let asset_id = control
        .register_asset_buffer(
            Some("loop".into()),
            AudioBuffer::from_planar(1, 480, vec![0.25; 480]),
            48_000,
        )
        .unwrap();
    let asset = control.asset(asset_id).unwrap();
    control
        .register_event(
            EventDefinition::new("SFX.Loop", BusId::MASTER)
                .with_clip(ClipDefinition::new(asset))
                .with_selection(SelectionMode::Single)
                .with_loop_mode(LoopMode::Loop),
        )
        .unwrap();
    control.play_event("SFX.Loop").unwrap();
    assert!(control.unregister_event("SFX.Loop"));
    assert!(control.event_id("SFX.Loop").is_none());
    assert!(control.play_event("SFX.Loop").is_err());

    for _ in 0..20 {
        let mut out = AudioBuffer::new(2, 128);
        renderer.render_planar(&mut out);
        control.maintain();
    }
    let stats = control.stats();
    assert_eq!(stats.active_voices, 1);
    assert_eq!(stats.dropped_commands, 0);
}
