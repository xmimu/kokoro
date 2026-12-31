//! Render repeatable broadband noise through yaw, elevation and abrupt turns.
//! The DC pass isolates motion-induced steps from the input waveform.
use kokoro_engine::{ClipDefinition, EngineConfig, EventDefinition, PlayOptions, create_engine};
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let file = args.next().ok_or("expected bank")?;
    let path = args.next().ok_or("expected output wav")?;
    let nearest = match args.next().as_deref().and_then(|s| s.to_str()) {
        None => false,
        Some("--nearest") => true,
        _ => return Err("usage: hrtf_turn FILE OUT.wav [--nearest]".into()),
    };
    for dc in [true, false] {
        let mut bank = CompiledHrtf::load(&file)?.bank;
        if !nearest {
            bank.enable_bilinear_interpolation()?;
        }
        let rate = bank.sample_rate();
        let n = rate as usize * 6;
        let (control, mut renderer) = create_engine(
            EngineConfig::new(AudioConfig {
                sample_rate: rate,
                max_block_size: 128,
                ..Default::default()
            })
            .with_max_voices(1),
        )?;
        control.set_binaural(BinauralMode::Hrir(bank))?;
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
                "rate={rate} nearest={nearest} dc_step_p99={} dc_step_max={}",
                jumps[jumps.len() * 99 / 100],
                jumps.last().unwrap()
            );
        } else {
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
                out.write_sample((x * 32767.).round() as i16)?;
            }
            out.finalize()?;
        }
    }
    Ok(())
}
