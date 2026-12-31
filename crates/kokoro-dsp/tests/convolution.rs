use kokoro_dsp::{
    AudioEffect, CONVOLUTION_LATENCY as P, ConvolutionReverb, MAX_CONVOLUTION_FRAMES,
};
use kokoro_types::{AudioBuffer, AudioConfig};

#[test]
fn validates_responses_before_allocation() {
    for (ir, n) in [
        (&[][..], 1),
        (&[0.][..], 1),
        (&[1.][..], 0),
        (&[1.][..], 2),
        (&[1., 2., 3.][..], 3),
        (&[1., f32::NAN][..], 2),
        (&[17.][..], 1),
    ] {
        assert!(ConvolutionReverb::new(ir, n).is_none());
    }
    assert!(ConvolutionReverb::new(&vec![1.; MAX_CONVOLUTION_FRAMES + 1], 1).is_none());
}

fn run(
    effect: &mut ConvolutionReverb,
    signal: &[f32],
    channels: u16,
    chunks: &[usize],
) -> Vec<[f32; 2]> {
    let mut out = vec![];
    let mut b = AudioBuffer::new(channels, *chunks.iter().max().unwrap() + 3);
    let mut sizes = chunks.iter().cycle();
    while out.len() < signal.len() {
        let n = (*sizes.next().unwrap()).min(signal.len() - out.len());
        b.samples_mut().fill(-32.);
        for i in 0..n {
            let sample = signal[out.len() + i];
            if channels == 2 {
                *b.sample_mut(0, i) = 1.5 * sample;
                *b.sample_mut(1, i) = 0.5 * sample;
            } else {
                *b.sample_mut(0, i) = sample;
            }
        }
        effect.process(&mut b, n);
        for j in 0..channels as usize {
            assert!(b.channel(j)[n..].iter().all(|&x| x == -32.));
        }
        out.extend((0..n).map(|i| [b.channel(0)[i], b.channel(usize::from(channels > 1))[i]]));
    }
    out
}

#[test]
fn partition_wrap_matches_scalar_convolution_including_full_tail() {
    for width in [1, 2] {
        let mut ir: Vec<f32> = (0..(2 * P + 19) * width)
            .map(|i| (0.139 * i as f32).sin() * 0.002)
            .collect();
        ir[0] = 0.5;
        ir[P * width] = -0.25;
        *ir.last_mut().unwrap() = 0.33;
        let mut fx = ConvolutionReverb::new(&ir, width as u16).unwrap();
        fx.prepare(&AudioConfig::stereo_48k());
        assert_eq!(fx.latency_frames(), P);
        assert_eq!(fx.tail_frames(), P + ir.len() / width - 1);
        let mut signal = vec![0.; 13];
        signal.extend((0..(9 * P + 5)).map(|i| (0.077 * i as f32).cos() * 0.25));
        signal.resize(signal.len() + fx.tail_frames() + 10, 0.);
        let a = run(&mut fx, &signal, 2, &[1, 3, 127, 769, 16, 256]);
        let b = run(&mut fx, &signal, 2, &[512]);
        assert_eq!(a, b);
        let folded = run(&mut fx, &signal, 1, &[89]);
        for (i, frame) in a.iter().enumerate() {
            for (ch, &actual) in frame.iter().enumerate() {
                let expected: f64 = ir
                    .chunks_exact(width)
                    .enumerate()
                    .filter_map(|(k, h)| {
                        let x = signal[i.checked_sub(P + k)?];
                        Some(f64::from(x) * f64::from(h[ch % width]))
                    })
                    .sum();
                assert!(
                    (f64::from(actual) - expected).abs() < 2e-6,
                    "at {i}: {actual} != {expected}"
                );
            }
            assert!((folded[i][0] - (frame[0] + frame[1]) * 0.5).abs() < 2e-6);
        }
    }
}

#[test]
fn reset_discards_pending_overlap_and_history_even_at_maximum_length() {
    let mut ir = vec![0.; MAX_CONVOLUTION_FRAMES];
    ir[1] = 0.5;
    *ir.last_mut().unwrap() = -0.75;
    let mut fx = ConvolutionReverb::new(&ir, 1).unwrap();
    assert!(fx.resident_bytes() < 3 * 1024 * 1024);
    run(&mut fx, &vec![1.; P * 3 + 5], 2, &[37]);
    fx.reset();
    let mut impulse = vec![0.; 1 + fx.tail_frames() + 1];
    impulse[0] = 1.;
    let pcm = run(&mut fx, &impulse, 2, &[1, 64, 1024]);
    for (i, &[l, r]) in pcm.iter().enumerate() {
        let expected = if i == P + 1 {
            0.5
        } else if i == fx.tail_frames() {
            -0.75
        } else {
            0.
        };
        assert_eq!(l, r);
        assert!((l - expected).abs() < 2e-6, "frame {i}: {l}");
    }
}
