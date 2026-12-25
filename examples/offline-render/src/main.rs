use std::f32::consts::PI;

use kokoro::backend::write_wav_file;
use kokoro::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "kokoro_offline.wav".to_string());

    let config = EngineConfig::new(AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        max_block_size: 512,
    })
    .with_max_voices(64);
    let (control, mut renderer) = create_engine(config)?;

    // Buses: Master -> Music, SFX. Apply a safety limiter to master.
    let music_bus = control.create_bus("Music", None)?;
    let sfx_bus = control.create_bus("SFX", None)?;
    control.set_bus_volume(music_bus, 0.6)?;
    control.set_bus_volume(sfx_bus, 0.8)?;
    control.add_bus_effect(BusId::MASTER, Box::new(Limiter::new(0.95)))?;
    control.add_bus_effect(sfx_bus, Box::new(Biquad::low_pass(2_500.0, 0.7)))?;

    // Decode a WAV fixture through the real asset pipeline.
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.wav"
    );
    let tone_asset_id = control.load_asset_file(fixture)?;
    let tone_asset = control.asset(tone_asset_id).unwrap();
    println!(
        "Loaded {}: {} Hz -> {} Hz, {:.2}s",
        fixture,
        tone_asset.metadata.original_sample_rate,
        tone_asset.metadata.sample_rate,
        tone_asset.duration_seconds()
    );

    // A second, generated asset demonstrates registering PCM directly.
    let generated_frames = 24_000;
    let generated_data: Vec<f32> = (0..generated_frames)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            let env = (1.0 - t * 2.0).max(0.0);
            0.35 * env * (2.0 * PI * 880.0 * t).sin()
        })
        .collect();
    let generated_id = control.register_asset_buffer(
        Some("generated_880".to_string()),
        AudioBuffer::from_planar(1, generated_frames, generated_data),
        48_000,
    )?;
    let generated_asset = control.asset(generated_id).unwrap();

    let music = EventDefinition::new("Music.Tone", music_bus)
        .with_clip(ClipDefinition::new(tone_asset.clone()).with_volume(0.7))
        .with_selection(SelectionMode::Single)
        .with_loop_mode(LoopMode::Loop)
        .with_fades(100.0, 300.0);
    control.register_event(music)?;

    let sfx = EventDefinition::new("SFX.Tone", sfx_bus)
        .with_clip(ClipDefinition::new(tone_asset.clone()).with_weight(0.7))
        .with_clip(ClipDefinition::new(generated_asset).with_weight(0.3))
        .with_selection(SelectionMode::WeightedRandom)
        .with_priority(150)
        .with_randomization(0.25, 2.0)
        .with_concurrency(3, ConcurrencyMode::StealOldest)
        .with_fades(2.0, 20.0);
    control.register_event(sfx)?;

    let spatial = EventDefinition::new("SFX.Spatial", sfx_bus)
        .with_clip(ClipDefinition::new(tone_asset).with_volume(0.8))
        .with_selection(SelectionMode::Single)
        .with_spatial(SpatialConfig {
            min_distance: 1.0,
            max_distance: 30.0,
            attenuation: AttenuationModel::Linear,
            gain: 1.0,
        })
        .with_loop_mode(LoopMode::Loop)
        .with_fades(20.0, 50.0)
        .with_priority(100);
    control.register_event(spatial)?;

    // Listener at origin facing -Z (Godot convention).
    control.set_listener(Listener::default())?;
    let emitter = control.create_emitter()?;
    control.set_emitter_position(emitter, [6.0, 0.0, -4.0])?;

    // Compose 5 seconds of audio, changing commands over time.
    let total_frames = 48_000 * 5;
    let chunk_frames = 4_800; // 100 ms
    let mut output = AudioBuffer::new(2, total_frames);

    control.play_event("Music.Tone")?;
    control.play_event_with("SFX.Spatial", PlayOptions::new().on_emitter(emitter))?;

    let mut offset = 0;
    let mut step = 0;
    while offset < total_frames {
        let frames = (total_frames - offset).min(chunk_frames);
        // Make the emitter orbit around the listener.
        let angle = step as f32 * 0.25;
        control.set_emitter_position(emitter, [angle.cos() * 6.0, 0.0, angle.sin() * 6.0])?;

        if step % 4 == 0 {
            control.play_event_with("SFX.Tone", PlayOptions::new().with_volume(0.7))?;
        }
        if step == 25 {
            // Fade the SFX bus down in the second half.
            control.set_bus_volume(sfx_bus, 0.35)?;
        }
        if step == 40 {
            control.stop_all_with_fade(300.0)?;
        }

        control.tick_logic();
        let mut rendered = AudioBuffer::new(2, frames);
        renderer.render_planar(&mut rendered);
        output.copy_prefix_into_at(offset, &rendered, frames);
        control.maintain();
        offset += frames;
        step += 1;
    }

    write_wav_file(&output_path, &output, 48_000)?;
    let stats = control.stats();
    println!(
        "Wrote {output_path} ({} frames, peak {:.3})",
        output.frames(),
        output.peak()
    );
    println!("Stats: {stats:?}");
    Ok(())
}
