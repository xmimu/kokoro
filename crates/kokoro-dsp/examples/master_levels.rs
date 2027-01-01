use kokoro_dsp::MasterMeter;
use kokoro_types::AudioBuffer;
fn main() {
    for rate in [44100, 48000, 96000, 192000] {
        for freq in [1000., rate as f64 / 4.] {
            let n = rate / 2;
            let pcm = (0..n)
                .map(|i| {
                    ((i as f64 * freq / rate as f64 + 0.125) * std::f64::consts::TAU).sin() as f32
                        * 0.1
                })
                .collect();
            let x = AudioBuffer::from_planar(1, n, pcm);
            let (l, p) = MasterMeter::new(rate as u32, 1).measure(&x, n);
            println!(
                "{rate} Hz / {freq} Hz: {l:.3} LUFS, {:.3} dBTP, {:.3} dBFS",
                20. * p.log10(),
                20. * x.peak_prefix(n).log10()
            );
            if freq == 1000. {
                assert!((l + 23.).abs() < 0.1);
            }
            assert!((p - 0.1).abs() < 0.005);
        }
    }
}
