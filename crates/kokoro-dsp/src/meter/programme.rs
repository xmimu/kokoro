//! Offline integrated loudness. Reuses the monitor's filters, with no changes
//! to its realtime work or state.
use super::{AudioBuffer, MasterMeter};

/// Offline programme measurements. Levels in dB have a floor of -120.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct ProgrammeMeter {
    /// Integrated K-weighted loudness. Check gated_windows before normalizing.
    pub integrated_lufs: f32,
    /// Maximum fourfold interpolated absolute amplitude, including original PCM.
    pub true_peak: f32,
    pub true_peak_dbtp: f32,
    /// Complete 400 ms windows on the 100 ms grid.
    pub windows: usize,
    /// Windows above -70 LUFS.
    pub absolute_windows: usize,
    /// Windows also above the relative gate (-10 LU from the absolute-gated mean).
    pub gated_windows: usize,
}

/// Analyze one nonempty, interleaved mono or stereo programme offline.
/// Accepts 8000..=384000 Hz and finite PCM, including values above full scale.
/// Returns None on invalid shape/rate or numerical overflow. No full window
/// or no audible content gives zero gated windows and -120 integrated LUFS.
/// This synchronous operation allocates. Do not call from an audio callback.
pub fn analyze_programme(pcm: &[f32], rate: u32, channels: u16) -> Option<ProgrammeMeter> {
    let width = usize::from(channels);
    if !(8000..=384000).contains(&rate)
        || !(1..=2).contains(&width)
        || pcm.is_empty()
        || !pcm.len().is_multiple_of(width)
    {
        return None;
    }
    let mut meter = MasterMeter::new(rate, width);
    let window = meter.energy.len();
    let mut input = AudioBuffer::new(channels, (rate as usize).div_ceil(10));
    let mut energies = Vec::new();
    let mut peak = 0f32;
    // Carry fractional frames (e.g. 11025 Hz) rather than accumulating drift.
    let mut remainder = 0;
    let mut pos = 0;
    let frames = pcm.len() / width;
    while pos < frames {
        remainder += rate as usize;
        let hop = remainder / 10;
        remainder %= 10;
        let n = hop.min(frames - pos);
        for c in 0..width {
            for (i, x) in input.channel_mut(c)[..n].iter_mut().enumerate() {
                *x = pcm[(pos + i) * width + c];
                if !x.is_finite() {
                    return None;
                }
            }
        }
        peak = peak.max(meter.measure(&input, n).1);
        pos += n;
        if pos >= window && n == hop {
            energies.push((meter.sum / window as f64).max(0.));
        }
    }
    // Drain all 24-tap interpolation phases. Padding contributes to peak
    // only, never to the programme's energy or number of gating windows.
    input.samples_mut().fill(0.);
    peak = peak.max(meter.measure(&input, meter.phases[0].len() - 1).1);
    if !peak.is_finite() {
        return None;
    }
    let windows = energies.len();
    let threshold = 10f64.powf((-70. + 0.691) / 10.);
    energies.retain(|&e| e > threshold);
    let absolute_windows = energies.len();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let relative = mean(&energies) * 0.1;
    energies.retain(|&e| e > relative);
    Some(ProgrammeMeter {
        integrated_lufs: (-0.691 + 10. * mean(&energies).log10()).max(-120.) as f32,
        true_peak: peak,
        true_peak_dbtp: (20. * peak.log10()).max(-120.),
        windows,
        absolute_windows,
        gated_windows: energies.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(rate: usize, amplitude: f32) -> Vec<f32> {
        (0..rate)
            .map(|i| {
                amplitude * (std::f64::consts::TAU * 1000. * i as f64 / rate as f64).sin() as f32
            })
            .collect()
    }
    #[test]
    fn calibration_and_two_equal_channels() {
        for rate in [11025, 44100, 48000, 96000, 192000] {
            let pcm = tone(rate, 0.1);
            let mono = analyze_programme(&pcm, rate as u32, 1).unwrap();
            let stereo = analyze_programme(
                &pcm.iter().flat_map(|&x| [x, -x]).collect::<Vec<_>>(),
                rate as u32,
                2,
            )
            .unwrap();
            assert_eq!((mono.windows, mono.gated_windows), (7, 7));
            assert!((mono.integrated_lufs + 23.).abs() < 0.2, "{mono:?}");
            assert!((stereo.integrated_lufs - mono.integrated_lufs - 3.0103).abs() < 0.001);
            assert_eq!(mono.true_peak, stereo.true_peak);
        }
    }
    #[test]
    fn gates_use_power_and_only_complete_windows() {
        let mut pcm = tone(48000, 0.1);
        pcm.extend(tone(48000, 0.001));
        pcm.extend(tone(48000, 0.00001));
        pcm.extend([0.; 4799]);
        let result = analyze_programme(&pcm, 48000, 1).unwrap();
        assert_eq!(
            (
                result.windows,
                result.absolute_windows,
                result.gated_windows
            ),
            (27, 20, 10)
        );
        // Seven full loud windows and 75%, 50%, 25% at the boundary.
        assert!((result.integrated_lufs - (-23. + 10. * 0.85f32.log10())).abs() < 0.1);
    }
    #[test]
    fn short_clip_peak_includes_fir_tail_and_silence_is_finite() {
        let short = analyze_programme(&[1., 1.], 48000, 1).unwrap();
        assert_eq!(short.windows, 0);
        assert!(short.true_peak > 1.2 && short.true_peak_dbtp > 1.);
        let silence = analyze_programme(&[0.; 19200], 48000, 1).unwrap();
        assert_eq!(
            (
                silence.windows,
                silence.absolute_windows,
                silence.gated_windows
            ),
            (1, 0, 0)
        );
        assert_eq!(
            (silence.integrated_lufs, silence.true_peak_dbtp),
            (-120., -120.)
        );
    }
    #[test]
    fn invalid_input() {
        for (pcm, rate, ch) in [
            (&[][..], 48000, 1),
            (&[1.], 48000, 2),
            (&[1.], 1, 1),
            (&[0.], 48000, 0),
            (&[f32::NAN], 48000, 1),
            (&[f32::INFINITY], 48000, 1),
        ] {
            assert!(analyze_programme(pcm, rate, ch).is_none());
        }
    }
}
