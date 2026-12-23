//! Realtime-safe DSP effects for Kokoro.
//!
//! Every effect implements [`AudioEffect`] and processes a planar
//! [`AudioBuffer`] in place. All memory allocation happens in
//! [`AudioEffect::prepare`], which is called on a control thread before the
//! effect is handed to the audio thread.

#![forbid(unsafe_code)]

mod biquad;
mod chorus;
mod compressor;
mod delay;
mod effect;
mod gain;
mod limiter;
mod pan;
mod reverb;
mod smoothed;

pub use biquad::{Biquad, FilterKind};
pub use chorus::Chorus;
pub use compressor::Compressor;
pub use delay::Delay;
pub use effect::{AudioEffect, EffectChain, ParamDesc, ParamKind};
pub use gain::Gain;
pub use limiter::Limiter;
pub use pan::Pan;
pub use reverb::Reverb;
pub use smoothed::SmoothedValue;
