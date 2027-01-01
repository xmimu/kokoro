//! Render repeatable broadband noise through yaw, elevation and abrupt turns.
//! The DC pass isolates motion-induced steps from the input waveform.
//! With --parametric, FILE supplies only the sample rate. --match-rms applies
//! one gain to both ears over the full noise clip. It never scales the DC pass.
use kokoro_engine::{
    ClipDefinition, EngineConfig, EventDefinition, PlayOptions, SpatialProfile, create_engine,
};
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::{BinauralMode, Listener};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use std::f32::consts::TAU;

fn pose(t: f32) -> Listener {
    let (yaw, pitch) = if t < 2. {
        (TAU * t, 0.)
    } else if t < 4. {
        (0., (15. + 50. * (TAU * (t - 2.) - 0.3).sin()).to_radians())
    } else {
        (
            if (((t - 4.) * 4.) as u32).is_multiple_of(2) {
                TAU / 4.
            } else {
                -TAU / 4.
            },
            0.,
        )
    };
    let (s, c) = yaw.sin_cos();
    let (y, r) = pitch.sin_cos();
    Listener {
        forward: [s * r, -y, -c * r],
        up: [s * y, r, -c * y],
        ..Default::default()
    }
}

// RMS uses the mean square of both channels, not the mono sum. Keep the
// render's interaural and temporal level changes. This is not LUFS matching.
fn matching_gain(rms: f64, peak: f32) -> Result<f64, &'static str> {
    let gain = 10f64.powf(-32. / 20.) / rms;
    if !gain.is_finite() || f64::from(peak) * gain > 0.9 {
        return Err("cannot reach -32 dBFS RMS with peak headroom");
    }
    Ok(gain)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let file = args.next().ok_or("expected bank")?;
    let path = args.next().ok_or("expected output wav")?;
    let mut mode = "bilinear";
    let mut match_rms = false;
    let mut profile = SpatialProfile::Auto;
    for arg in args {
        match arg.to_str() {
            Some("--low") if profile == SpatialProfile::Auto => profile = SpatialProfile::HrtfLow,
            Some("--medium") if profile == SpatialProfile::Auto => {
                profile = SpatialProfile::HrtfMedium
            }
            Some("--nearest") if mode == "bilinear" => mode = "nearest",
            Some("--parametric") if mode == "bilinear" => mode = "parametric",
            Some("--match-rms") if !match_rms => match_rms = true,
            _ => {
                return Err(
                    "usage: hrtf_turn FILE OUT.wav [--nearest|--parametric] [--match-rms] [--low|--medium]".into(),
                );
            }
        }
    }
    for dc in [true, false] {
        let mut bank = CompiledHrtf::load(&file)?.bank;
        let rate = bank.sample_rate();
        let binaural = if mode == "parametric" {
            BinauralMode::Parametric
        } else {
            if mode == "bilinear" {
                bank.enable_bilinear_interpolation()?;
            }
            BinauralMode::Hrir(bank)
        };
        let n = rate as usize * 6;
        let (control, mut renderer) = create_engine(
            EngineConfig::new(AudioConfig {
                sample_rate: rate,
                max_block_size: 128,
                ..Default::default()
            })
            .with_max_voices(1),
        )?;
        control.set_binaural(binaural)?;
        let mut seed = 13u32;
        let mut low = 0.;
        let signal = (0..n)
            .map(|i| {
                if dc {
                    return 0.125;
                }
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let white = seed as i32 as f32 / 2147483648.;
                low += 0.15 * (white - low);
                let envelope = (i.min(n - i - 1) as f32 / (0.02 * rate as f32)).min(1.);
                (0.08 * white + 0.24 * low) * envelope
            })
            .collect();
        let id =
            control.register_asset_buffer(None, AudioBuffer::from_planar(1, n, signal), rate)?;
        control.register_event(
            EventDefinition::new("turn", BusId::MASTER)
                .with_spatial_profile(profile)
                .with_clip(ClipDefinition::new(control.asset(id).unwrap()))
                .with_fades(0., 0.),
        )?;
        control.play_event_with("turn", PlayOptions::new().at_position([0., 0., -1.]))?;
        let mut pcm = vec![[0.; 2]; n];
        for (block, frames) in pcm.chunks_mut(128).enumerate() {
            control.set_listener(pose((block * 128) as f32 / rate as f32))?;
            renderer.render_interleaved(frames.as_flattened_mut());
            control.maintain();
        }
        let peak = pcm.as_flattened().iter().fold(0f32, |x, y| x.max(y.abs()));
        if peak == 0. || peak >= 1. || !pcm.as_flattened().iter().all(|x| x.is_finite()) {
            return Err("invalid or clipped output".into());
        }
        if dc {
            let mut jumps: Vec<_> = pcm[512..]
                .windows(2)
                .map(|w| (w[0][0] - w[1][0]).abs().max((w[0][1] - w[1][1]).abs()))
                .collect();
            jumps.sort_unstable_by(f32::total_cmp);
            println!(
                "rate={rate} mode={mode} profile={profile:?} dc_step_p99={} dc_step_max={}",
                jumps[jumps.len() * 99 / 100],
                jumps.last().unwrap()
            );
        } else {
            let energy: f64 = pcm
                .as_flattened()
                .iter()
                .map(|&x| f64::from(x).powi(2))
                .sum();
            let rms = (energy / (2 * n) as f64).sqrt();
            let gain = if match_rms {
                matching_gain(rms, peak)?
            } else {
                1.
            };
            println!("render_rms={rms:.8} render_peak={peak:.8} wav_gain={gain:.8}");
            let mut out = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: rate,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            for x in pcm.as_flattened() {
                out.write_sample(((x * 32767.) as f64 * gain).round() as i16)?;
            }
            out.finalize()?;
        }
    }
    Ok(())
}

#[test]
fn matching_preserves_headroom_or_rejects_the_clip() {
    let gain = matching_gain(0.01, 0.2).unwrap();
    assert!((20. * (gain * 0.01).log10() + 32.).abs() < 1e-9);
    assert!(matching_gain(0., 0.).is_err());
    assert!(matching_gain(0.001, 0.3).is_err());
}
