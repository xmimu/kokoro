use std::f32::consts::FRAC_PI_4;

use kokoro_types::{AudioBuffer, AudioConfig};

use crate::{AudioEffect, ParamDesc, ParamKind, SmoothedValue};

const PARAMS: &[ParamDesc] = &[ParamDesc {
    name: "pan",
    unit: "normalized",
    kind: ParamKind::Float {
        min: -1.0,
        max: 1.0,
    },
}];

/// Constant-power stereo panner.
///
/// `pan = -1.0` is hard left, `0.0` is centered and `1.0` is hard right.
/// Mono buffers are left unchanged.
pub struct Pan {
    pan: SmoothedValue,
    smoothing_ms: f32,
}

impl Pan {
    /// Creates a pan effect centered at `0.0` with `5 ms` smoothing.
    pub fn new(pan: f32) -> Self {
        Self {
            pan: SmoothedValue::new(crate::finite_or(pan, 0.0).clamp(-1.0, 1.0), 48_000, 5.0),
            smoothing_ms: 5.0,
        }
    }

    /// Creates a pan effect with a custom smoothing time.
    pub fn with_smoothing(pan: f32, smoothing_ms: f32) -> Self {
        Self {
            pan: SmoothedValue::new(
                crate::finite_or(pan, 0.0).clamp(-1.0, 1.0),
                48_000,
                smoothing_ms,
            ),
            smoothing_ms,
        }
    }

    /// Sets the target pan position.
    pub fn set_pan(&mut self, pan: f32) {
        self.pan.set_target(pan.clamp(-1.0, 1.0));
    }

    /// Sets the pan position immediately.
    pub fn set_pan_immediate(&mut self, pan: f32) {
        self.pan
            .set_immediate(crate::finite_or(pan, self.pan.current()).clamp(-1.0, 1.0));
    }

    /// Returns the current pan position.
    pub fn pan(&self) -> f32 {
        self.pan.current()
    }
}

impl AudioEffect for Pan {
    fn name(&self) -> &'static str {
        "pan"
    }

    fn prepare(&mut self, config: &AudioConfig) {
        self.pan = SmoothedValue::from_config(self.pan.target(), config, self.smoothing_ms);
    }

    fn process(&mut self, buffer: &mut AudioBuffer, frames: usize) {
        if buffer.channels() < 2 {
            return;
        }
        let frames = frames.min(buffer.frames());
        for frame in 0..frames {
            let pan = self.pan.next().clamp(-1.0, 1.0);
            let angle = (pan + 1.0) * FRAC_PI_4;
            let left = angle.cos();
            let right = angle.sin();
            *buffer.sample_mut(0, frame) *= left;
            *buffer.sample_mut(1, frame) *= right;
        }
    }

    fn reset(&mut self) {
        let target = self.pan.target();
        self.pan.set_immediate(target);
    }

    fn set_param(&mut self, param: &str, value: f32) -> bool {
        match param {
            "pan" => {
                self.set_pan(value);
                true
            }
            _ => false,
        }
    }

    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Pan>()
    }

    fn params(&self) -> &'static [ParamDesc] {
        PARAMS
    }
    fn param_value(&self, param: &str) -> Option<f32> {
        (param == "pan").then(|| self.pan.target())
    }
}

impl std::fmt::Debug for Pan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pan")
            .field("pan", &self.pan.current())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_left_silences_right_channel() {
        let config = AudioConfig::stereo_48k();
        let mut pan = Pan::new(-1.0);
        pan.prepare(&config);
        pan.set_pan_immediate(-1.0);
        let mut buffer = AudioBuffer::new(2, 8);
        buffer.samples_mut().fill(1.0);
        let frames = buffer.frames();
        pan.process(&mut buffer, frames);
        assert!(buffer.channel(1).iter().all(|&s| s.abs() < 1e-6));
        assert!(buffer.channel(0).iter().all(|&s| (s - 1.0).abs() < 1e-5));
    }
}
