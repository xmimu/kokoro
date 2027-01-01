//! Realtime-safe DSP effects for Kokoro.
//!
//! Every effect implements [`AudioEffect`] and processes a planar
//! [`AudioBuffer`](kokoro_types::AudioBuffer) in place. All memory allocation happens in
//! [`AudioEffect::prepare`], which is called on a control thread before the
//! effect is handed to the audio thread.

#![forbid(unsafe_code)]

mod biquad;
mod chorus;
mod compressor;
mod delay;
mod effect;
mod eq;
mod gain;
mod limiter;
mod pan;
mod reverb;
mod smoothed;
mod true_peak;

pub use biquad::{Biquad, FilterKind};
pub use chorus::Chorus;
pub use compressor::Compressor;
pub use delay::Delay;
pub use effect::{AudioEffect, EffectChain, ParamDesc, ParamKind};
pub use eq::{EqBand, EqKind, MAX_EQ_BANDS, ParametricEq};
pub use gain::Gain;
pub use limiter::Limiter;
pub use pan::Pan;
pub use reverb::Reverb;
pub use smoothed::SmoothedValue;
pub use true_peak::{MIN_TRUE_PEAK_FRAMES, TruePeakLimiter};

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn decay_repeats(feedback: f32) -> usize {
    if feedback <= 0.0 {
        1
    } else {
        (1e-5_f32.ln() / feedback.ln()).ceil() as usize + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokoro_types::{AudioBuffer, AudioConfig};

    #[test]
    fn built_in_constructors_do_not_poison_output_with_nonfinite_parameters() {
        let mut effects: Vec<Box<dyn AudioEffect>> = vec![
            Box::new(Gain::new(f32::NAN)),
            Box::new(Pan::new(f32::NAN)),
            Box::new(Biquad::low_pass(f32::NAN, f32::NAN)),
            Box::new(Delay::new(f32::NAN, f32::NAN, f32::NAN)),
            Box::new(Limiter::new(f32::NAN)),
            Box::new(Compressor::new(f32::NAN, f32::NAN, f32::NAN, f32::NAN)),
            Box::new(
                Reverb::new(f32::NAN, f32::NAN, f32::NAN)
                    .with_width(f32::NAN)
                    .with_dry(f32::NAN),
            ),
            Box::new(Chorus::new(f32::NAN, f32::NAN, f32::NAN, f32::NAN)),
        ];
        for effect in &mut effects {
            effect.prepare(&AudioConfig::default());
            let mut buffer = AudioBuffer::from_planar(2, 64, vec![0.5; 128]);
            effect.process(&mut buffer, 64);
            assert!(
                buffer.samples().iter().all(|sample| sample.is_finite()),
                "{}",
                effect.name()
            );
        }
    }
}
mod meter;
pub use meter::{MasterMeter, ProgrammeMeter, analyze_programme};
mod room;
pub use room::RoomReverb;
mod convolution;
pub use convolution::{CONVOLUTION_LATENCY, ConvolutionReverb, MAX_CONVOLUTION_FRAMES};
