//! Render one impulse per measurement through the engine and verify both channels.
use kokoro_engine::{
    ClipDefinition, EngineConfig, EventDefinition, PlayOptions, SpatialProfile, create_engine,
};
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::BinauralMode;
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected a .khrtf file")?;
    let CompiledHrtf { mut bank, metadata } = CompiledHrtf::load(path)?;
    let mut profiles = false;
    let mut interpolated = false;
    for arg in args {
        match arg.to_str() {
            Some("--bilinear") if !interpolated => {
                bank.enable_bilinear_interpolation()?;
                interpolated = true;
            }
            Some("--spherical") if !interpolated => {
                bank.enable_spherical_interpolation()?;
                interpolated = true;
            }
            Some("--profiles") if !profiles => profiles = true,
            _ => return Err("usage: check_hrtf FILE [--bilinear|--spherical] [--profiles]".into()),
        }
    }
    println!("{metadata:#?}");
    let reference: Vec<_> = bank.measurements().map(|(d, h)| (d, h.to_vec())).collect();
    let mut frames = vec![[0.; 2]; bank.max_taps() + 1];
    let rate = bank.sample_rate();
    let config = EngineConfig::new(AudioConfig {
        sample_rate: rate,
        max_block_size: 64,
        ..Default::default()
    })
    .with_max_voices(1);
    let (control, mut renderer) = create_engine(config)?;
    control.set_binaural(BinauralMode::Hrir(bank))?;
    // Leave headroom even for responses at the maximum permitted ear L1.
    let asset = control.register_asset_buffer(
        None,
        AudioBuffer::from_planar(1, 1, vec![1. / 16.]),
        rate,
    )?;
    control.register_event(
        EventDefinition::new("impulse", BusId::MASTER)
            .with_clip(ClipDefinition::new(control.asset(asset).unwrap()))
            .with_fades(0., 0.),
    )?;
    let tiers = [
        SpatialProfile::Auto,
        SpatialProfile::HrtfHigh,
        SpatialProfile::HrtfMedium,
        SpatialProfile::HrtfLow,
    ];
    for &profile in &tiers[..if profiles { tiers.len() } else { 1 }] {
        if profiles {
            println!("profile={profile:?}");
        }
        let mut max_error = 0_f32;
        for (index, (direction, expected)) in reference.iter().enumerate() {
            control.play_event_with(
                "impulse",
                PlayOptions::new()
                    .at_position(*direction)
                    .with_spatial_profile(profile),
            )?;
            renderer.render_interleaved(frames.as_flattened_mut());
            for (i, frame) in frames.iter().enumerate() {
                let target = expected.get(i).copied().unwrap_or_default();
                for ear in 0..2 {
                    let error = (frame[ear] * 16. - target[ear]).abs();
                    if !error.is_finite() || error > 1e-5 {
                        return Err(format!(
                            "measurement {index}, frame {i}, ear {ear}, error {error}"
                        )
                        .into());
                    }
                    max_error = max_error.max(error);
                }
            }
            control.maintain();
            while control.poll_voice_event().is_some() {}
        }
        println!(
            "{} directions, {} taps, max absolute error {max_error}",
            reference.len(),
            frames.len() - 1
        );
    }
    Ok(())
}
