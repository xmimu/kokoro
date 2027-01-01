use kokoro_engine::{
    ClipDefinition, EngineConfig, EngineError, EventDefinition, LoadMode, ResamplingQuality,
    create_engine,
};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};
use std::f64::consts::TAU;
use std::io::Cursor;

fn wav(frequency: f64, frames: usize) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(
        &mut bytes,
        hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..frames {
        let phase = TAU * i as f64 / 48000.;
        writer
            .write_sample((8192. * (phase * frequency).sin()) as i16)
            .unwrap();
        writer
            .write_sample((8192. * (phase * 1000.).cos()) as i16)
            .unwrap();
    }
    writer.finalize().unwrap();
    bytes.into_inner()
}

fn run(
    wav: &[u8],
    mode: LoadMode,
    block: usize,
    pitch: f32,
    steps: &[(Option<ResamplingQuality>, usize)],
) -> [Vec<f32>; 2] {
    let (c, mut r) = create_engine(
        EngineConfig::new(AudioConfig {
            max_block_size: block,
            ..Default::default()
        })
        .with_max_voices(1),
    )
    .unwrap();
    let id = c
        .load_asset_bytes_with_mode("s", wav, Some("wav"), mode)
        .unwrap();
    c.register_event(
        EventDefinition::new("s", BusId::MASTER)
            .with_pitch(pitch)
            .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
    )
    .unwrap();
    c.play_event("s").unwrap();
    let mut pcm = [Vec::new(), Vec::new()];
    for &(quality, n) in steps {
        if let Some(quality) = quality {
            c.set_resampling_quality(quality).unwrap();
        }
        let mut data = AudioBuffer::new(2, n);
        r.render_planar_offline(&mut data);
        for (ch, out) in pcm.iter_mut().enumerate() {
            out.extend_from_slice(data.channel(ch));
        }
        c.maintain();
    }
    assert_eq!(c.stats().stream_underruns, 0);
    assert_eq!(c.stats().completed_voices, 1);
    pcm
}

fn amplitude(samples: &[f32], frequency: f64) -> f64 {
    let (mut real, mut imag) = (0., 0.);
    for (i, &v) in samples.iter().enumerate() {
        let phase = TAU * i as f64 * frequency / 48_000.;
        real += f64::from(v) * phase.cos();
        imag += f64::from(v) * phase.sin();
    }
    2. * real.hypot(imag) / samples.len() as f64
}

#[test]
fn high_preserves_fractional_passband_and_suppresses_aliases_and_images() {
    use ResamplingQuality::*;
    let wave = wav(18000., 9600);
    for mode in [LoadMode::DecompressOnLoad, LoadMode::Streaming] {
        for quality in [Linear, Balanced, High] {
            let fast = run(&wave, mode, 257, 1.5, &[(Some(quality), 6400)]);
            let alias = amplitude(&fast[0][128..5888], 21000.);
            let low = amplitude(&fast[1][128..5888], 1500.);
            assert!((low - 0.25).abs() < 0.002);
            let slow = run(&wave, mode, 257, 0.75, &[(Some(quality), 12800)]);
            let pass = amplitude(&slow[0][128..5888], 13500.);
            let image = amplitude(&slow[0][128..5888], 22500.);
            eprintln!(
                "{mode:?} {quality:?} alias={alias:.7} low={low:.7} pass={pass:.7} image={image:.7}"
            );
            match quality {
                Linear => assert!(alias > 0.1),
                Balanced => assert!(alias < 0.003),
                High => {
                    assert!(alias < 0.0001);
                    assert!((pass - 0.25).abs() < 0.001 && image < 0.0001);
                }
            }
            if quality != High {
                assert!(pass < 0.21 && image > 0.01);
            }
        }
    }
}

#[test]
fn changing_quality_preserves_cursor_through_stream_ring_wrap_and_exact_eof() {
    use ResamplingQuality::*;
    let wave = wav(8900., 24000);
    let steps = [
        (Some(Linear), 137),
        (Some(High), 11111),
        (Some(Balanced), 641),
        (Some(High), 7311),
    ];
    let reference = run(&wave, LoadMode::DecompressOnLoad, 512, 1.25, &steps);
    let mut start = 0;
    for (quality, n) in steps {
        let fixed = run(
            &wave,
            LoadMode::DecompressOnLoad,
            512,
            1.25,
            &[(quality, 19200)],
        );
        for ch in 0..2 {
            assert_eq!(
                &fixed[ch][start..start + n],
                &reference[ch][start..start + n]
            );
        }
        start += n;
    }
    for mode in [LoadMode::Streaming, LoadMode::DecompressOnLoad] {
        for block in [1, 64, 257] {
            let pcm = run(&wave, mode, block, 1.25, &steps);
            for ch in 0..2 {
                for (i, (&a, &b)) in pcm[ch].iter().zip(&reference[ch]).enumerate() {
                    assert!(
                        (a - b).abs() < 1e-6,
                        "{mode:?}, block {block}, ch {ch}, frame {i}: {a} != {b}"
                    );
                }
            }
        }
    }
    assert_eq!(
        run(
            &wave,
            LoadMode::DecompressOnLoad,
            257,
            1.25,
            &[(None, 19200)]
        ),
        run(
            &wave,
            LoadMode::DecompressOnLoad,
            257,
            1.25,
            &[(Some(Balanced), 19200)]
        )
    );
}

#[test]
fn short_stream_loops_repeat_the_filter_window_without_leaking_the_intro() {
    let wave = wav(7400., 128);
    for quality in [ResamplingQuality::Balanced, ResamplingQuality::High] {
        let play = |mode| {
            let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
            let id = c
                .load_asset_bytes_with_mode("loop", &wave, Some("wav"), mode)
                .unwrap();
            c.register_event(
                EventDefinition::new("loop", BusId::MASTER)
                    .with_loop_mode(kokoro_engine::LoopMode::Loop)
                    .with_pitch(1.25)
                    .with_clip(
                        ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(69, Some(76)),
                    ),
            )
            .unwrap();
            c.set_resampling_quality(quality).unwrap();
            c.play_event("loop").unwrap();
            let mut out = AudioBuffer::new(2, 256);
            r.render_planar_offline(&mut out);
            out
        };
        let a = play(LoadMode::Streaming);
        let b = play(LoadMode::DecompressOnLoad);
        for (i, (x, y)) in a.samples().iter().zip(b.samples()).enumerate() {
            assert!((x - y).abs() < 1e-6, "{quality:?} {i}: {x} != {y}");
        }
    }
}

#[test]
fn quality_command_retains_fifo_backpressure_and_close_errors() {
    let (c, mut r) = create_engine(EngineConfig::default().with_max_commands(1)).unwrap();
    c.set_resampling_quality(ResamplingQuality::High).unwrap();
    assert!(matches!(
        c.set_resampling_quality(ResamplingQuality::Linear),
        Err(EngineError::CommandQueueFull)
    ));
    r.render_block(1);
    drop(r);
    assert!(matches!(
        c.set_resampling_quality(ResamplingQuality::Balanced),
        Err(EngineError::Closed)
    ));
}

#[test]
fn seek_preserves_short_loop_filter_boundaries() {
    // A loud intro followed by a silent seven-frame loop.
    let mut bytes = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(
        &mut bytes,
        hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..128 {
        writer
            .write_sample(if i < 100 { 30000i16 } else { 0 })
            .unwrap();
    }
    writer.finalize().unwrap();
    for quality in [ResamplingQuality::Balanced, ResamplingQuality::High] {
        let (c, mut r) = create_engine(EngineConfig::default().with_max_voices(4)).unwrap();
        let id = c
            .load_asset_bytes_streaming("loop", bytes.get_ref(), Some("wav"))
            .unwrap();
        c.register_event(
            EventDefinition::new("loop", BusId::MASTER)
                .with_pitch(1.25)
                .with_loop_mode(kokoro_engine::LoopMode::Loop)
                .with_clip(
                    ClipDefinition::new(c.asset(id).unwrap()).with_loop_region(100, Some(107)),
                ),
        )
        .unwrap();
        c.set_resampling_quality(quality).unwrap();
        let h = c.play_event("loop").unwrap();
        r.render_block(1);
        c.seek_voice(h, 60. / 48000.).unwrap();
        let mut out = AudioBuffer::new(2, 100);
        r.render_planar_offline(&mut out);
        assert!(out.channel(0)[0] > 0.9);
        // First wrap after ceil((107 - 60) / 1.25) == 38 output frames.
        assert!(
            out.channel(0)[38..].iter().all(|x| x.abs() < 1e-6),
            "{quality:?}"
        );
    }
}

#[test]
fn high_speed_passband_and_alias_rejection_scale_through_sixteen_x() {
    // At 16x, 1125 Hz reaches 75% of output Nyquist, while 1875 Hz
    // folds back onto the very same bin. Sweep each separately.
    for (q, min_pass, max_alias) in [
        (ResamplingQuality::High, 0.248, 0.0003),
        (ResamplingQuality::Balanced, 0.22, 0.004),
    ] {
        for rate in [2., 4., 8., 16.] {
            for (frequency, pass) in [(18_000., true), (30_000., false)] {
                let wave = wav(frequency / f64::from(rate), rate as usize * 2048);
                let pcm = run(
                    &wave,
                    LoadMode::DecompressOnLoad,
                    257,
                    rate,
                    &[(Some(q), 2048)],
                );
                let stream = run(&wave, LoadMode::Streaming, 37, rate, &[(Some(q), 2048)]);
                for ch in 0..2 {
                    for (&a, &b) in pcm[ch].iter().zip(&stream[ch]) {
                        assert!((a - b).abs() < 1e-6, "{q:?} {rate} {ch}: {a} {b}");
                    }
                }
                let level = amplitude(&pcm[0][256..1792], 18_000.);
                assert!(
                    if pass {
                        level > min_pass
                    } else {
                        level < max_alias
                    },
                    "{q:?} rate={rate} frequency={frequency} measured={level}"
                );
            }
        }
    }
}

#[test]
fn near_unity_supersonic_tone_is_filtered_without_cursor_drift() {
    let rate = 1.015625;
    let wave = wav(24023.4375 / f64::from(rate), 4160);
    for (q, limit) in [
        (ResamplingQuality::Balanced, 0.045),
        (ResamplingQuality::High, 0.008),
    ] {
        let pcm = run(
            &wave,
            LoadMode::DecompressOnLoad,
            257,
            rate,
            &[(Some(q), 4096)],
        );
        let stream = run(&wave, LoadMode::Streaming, 37, rate, &[(Some(q), 4096)]);
        for ch in 0..2 {
            for (&a, &b) in pcm[ch].iter().zip(&stream[ch]) {
                assert!((a - b).abs() < 1e-6, "{q:?}: {a} {b}");
            }
        }
        // RMS includes all spurs. The input peak is 0.25 before WAV quantization.
        let energy = pcm[0][1024..3072]
            .iter()
            .map(|&x| f64::from(x).powi(2))
            .sum::<f64>();
        let ratio = (2. * energy / 2048.).sqrt() / 0.25;
        assert!(ratio < limit, "{q:?} folded RMS={ratio}");
    }
}
