use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[ParamDesc {
    name: "gain",
    unit: "linear",
    kind: ParamKind::Float { min: 0.0, max: 4.0 },
}];

/// Linear gain effect with click-free parameter smoothing.
pub struct Gain {
    gain: SmoothedValue,
    smoothing_ms: f32,
    sample_rate: u32,
}

impl Gain {
    /// Creates a gain effect with a default `5 ms` smoothing time.
    pub fn new(gain: f32) -> Self {
        Self::with_smoothing(gain, 5.)
    }

    /// Creates a gain effect with a custom smoothing time.
    pub fn with_smoothing(gain: f32, smoothing_ms: f32) -> Self {
        Self {
            gain: SmoothedValue::new(
                crate::finite_or(gain, 1.0).clamp(0., 4.),
                48_000,
                smoothing_ms,
            ),
            smoothing_ms,
            sample_rate: 48_000,
        }
    }

    /// Sets the target gain in `[0, 4]`. Non-finite updates are ignored.
    pub fn set_gain(&mut self, gain: f32) {
        if gain.is_finite() {
            self.gain.set_target(gain.clamp(0., 4.));
        }
    }

    /// Sets the target gain immediately without smoothing.
    pub fn set_gain_immediate(&mut self, gain: f32) {
        if gain.is_finite() {
            self.gain.set_immediate(gain.clamp(0., 4.));
        }
    }

    /// Returns the current (possibly smoothing) gain value.
    pub fn gain(&self) -> f32 {
        self.gain.current()
    }
}

impl AudioEffect for Gain {
    fn name(&self) -> &'static str {
        "gain"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.sample_rate = config.sample_rate;
        self.gain = SmoothedValue::from_config(self.gain.target(), config, self.smoothing_ms);
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        let channels = buffer.channels() as usize;
        let stride = buffer.frames();
        let frames = frames.min(stride);
        let data = buffer.samples_mut();
        if !self.gain.is_smoothing() {
            let gain = self.gain.current();
            if gain == 1.0 {
                return;
            }
            for channel in 0..channels {
                let start = channel * stride;
                for sample in &mut data[start..start + frames] {
                    *sample *= gain;
                }
            }
            return;
        }
        for frame in 0..frames {
            let gain = self.gain.next();
            for channel in 0..channels {
                data[channel * stride + frame] *= gain;
            }
        }
    }

    fn reset(&mut self) {
        let target = self.gain.target();
        self.gain.set_immediate(target);
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "gain" => {
                self.set_gain(value);
                true
            }
            _ => false,
        }
    }

    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Gain>()
    }

    fn params(&self) -> &'static [ParamDesc] {
        PARAMS
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        (param == "gain").then(|| self.gain.target())
    }
}

impl std::fmt::Debug for Gain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gain")
            .field("gain", &self.gain.current())
            .field("sample_rate", &self.sample_rate)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_gain_with_smoothing() {
        let config = AudioConfig::stereo_48k();
        let mut gain = Gain::new(0.0);
        gain.prepare(&config);
        gain.set_gain(1.0);
        let mut buffer = AudioBuffer::new(2, 480);
        buffer.samples_mut().fill(1.0);
        let frames = buffer.frames();
        gain.process(&mut buffer, frames);
        let left = buffer.channel(0);
        assert!(left[0] < left[1]);
        assert!((left[479] - 1.0).abs() < 1e-4);
    }
}
