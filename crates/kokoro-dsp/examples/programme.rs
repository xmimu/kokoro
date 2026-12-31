//! Offline gating and intersample peak probe, without external files.
use kokoro_dsp::analyze_programme;

fn main() {
    for rate in [44100, 48000, 96000, 192000] {
        let mut pcm = Vec::new();
        for amplitude in [0.1, 0.001, 0.00001] {
            pcm.extend((0..rate).map(|i| {
                amplitude * (std::f64::consts::TAU * 1000. * i as f64 / rate as f64).sin() as f32
            }));
        }
        let result = analyze_programme(&pcm, rate, 1).unwrap();
        println!("{rate} Hz: {result:?}");
        assert_eq!(
            (
                result.windows,
                result.absolute_windows,
                result.gated_windows
            ),
            (27, 20, 10)
        );
    }
    let tail = analyze_programme(&[1., 1.], 48000, 1).unwrap();
    println!("Two samples: {tail:?}");
    assert!(tail.true_peak_dbtp > 1. && tail.gated_windows == 0);
}
