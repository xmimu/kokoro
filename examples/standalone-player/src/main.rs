use std::time::Duration;

use kokoro::backend::CpalBackend;
use kokoro::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Match the engine format to the default output device.
    let audio = CpalBackend::default_output_audio_config()?;
    println!(
        "Output device format: {} Hz, {} ch",
        audio.sample_rate, audio.channels
    );

    let config = EngineConfig::new(audio).with_max_voices(32);
    let (control, renderer) = create_engine(config)?;

    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/tone_440_1s.wav"
    );
    let asset_id = control.load_asset_file(fixture)?;
    let asset = control.asset(asset_id).unwrap();
    let event = EventDefinition::new("SFX.Tone", BusId::MASTER)
        .with_clip(ClipDefinition::new(asset))
        .with_selection(SelectionMode::Single)
        .with_fades(5.0, 20.0);
    control.register_event(event)?;
    control.add_bus_effect(BusId::MASTER, Box::new(Limiter::new(0.95)))?;

    // Move the renderer into the CPAL audio callback.
    let stream = CpalBackend::start(renderer)?;

    control.play_event("SFX.Tone")?;
    control.play_event_with(
        "SFX.Tone",
        PlayOptions::new().with_volume(0.5).with_pitch(1.5),
    )?;

    std::thread::sleep(Duration::from_millis(1_200));
    let stats = control.stats();
    println!("Stats: {stats:?}");

    control.stop_all()?;
    std::thread::sleep(Duration::from_millis(200));
    drop(stream);
    println!("Done.");
    Ok(())
}
