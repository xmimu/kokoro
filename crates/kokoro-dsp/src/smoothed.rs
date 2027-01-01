use kokoro_types::AudioConfig;

/// Linearly smoothed scalar parameter.
///
/// Volume, pan and filter parameters are smoothed to avoid audible clicks when
/// the game changes them abruptly. The ramp is evaluated once per frame, so it
/// is safe to call [`SmoothedValue::next`] once per frame and reuse the value
/// for every channel of that frame.
#[derive(Clone, Copy, Debug)]
pub struct SmoothedValue {
    current: f32,
    target: f32,
    // Evaluate from the destination so small increments cannot stall or
    // accumulate rounding error beyond the target.
    step: f64,
    frames_remaining: u32,
    smoothing_frames: u32,
    sample_rate: u32,
}

impl SmoothedValue {
    /// Creates a smoothed value starting at `value`.
    ///
    /// `smoothing_ms` is the ramp length used for subsequent target changes.
    pub fn new(value: f32, sample_rate: u32, smoothing_ms: f32) -> Self {
        Self {
            current: value,
            target: value,
            step: 0.0,
            frames_remaining: 0,
            smoothing_frames: config_ms_to_frames(sample_rate, smoothing_ms),
            sample_rate,
        }
    }

    /// Creates a smoothed value from an [`AudioConfig`].
    pub fn from_config(value: f32, config: &AudioConfig, smoothing_ms: f32) -> Self {
        Self::new(value, config.sample_rate, smoothing_ms)
    }

    /// Starts a linear ramp toward `target`.
    ///
    /// If the current ramp is still running, the new ramp starts from the
    /// current interpolated value, so changes never jump.
    pub fn set_target(&mut self, target: f32) {
        if !target.is_finite() || target == self.target {
            return;
        }
        self.start_ramp(target);
    }

    /// Explicitly retime a ramp, even when the target is unchanged.
    pub fn ramp_to(&mut self, target: f32, duration_ms: f32) {
        if target.is_finite() {
            self.set_smoothing_ms(duration_ms);
            self.start_ramp(target);
        }
    }

    fn start_ramp(&mut self, target: f32) {
        self.target = target;
        if target == self.current || self.smoothing_frames == 0 {
            self.current = target;
            self.frames_remaining = 0;
            self.step = 0.0;
            return;
        }
        self.frames_remaining = self.smoothing_frames;
        self.step =
            (f64::from(target) - f64::from(self.current)) / f64::from(self.frames_remaining);
    }

    /// Sets the value immediately, cancelling any ramp.
    pub fn set_immediate(&mut self, value: f32) {
        self.current = value;
        self.target = value;
        self.step = 0.0;
        self.frames_remaining = 0;
    }

    /// Changes the smoothing duration for future ramps.
    pub fn set_smoothing_ms(&mut self, smoothing_ms: f32) {
        self.smoothing_frames = config_ms_to_frames(self.sample_rate, smoothing_ms);
    }

    /// Advances the ramp by one frame and returns the current value.
    #[allow(clippy::should_implement_trait)]
    #[inline]
    pub fn next(&mut self) -> f32 {
        if self.frames_remaining > 0 {
            self.frames_remaining -= 1;
            self.current = if self.frames_remaining == 0 {
                self.target
            } else {
                self.at_remaining(self.frames_remaining)
            };
        }
        self.current
    }

    /// Returns the value without advancing the ramp.
    pub fn current(&self) -> f32 {
        self.current
    }

    /// Returns the target value.
    pub fn target(&self) -> f32 {
        self.target
    }

    /// Returns `true` while a ramp is in progress.
    pub fn is_smoothing(&self) -> bool {
        self.frames_remaining > 0
    }

    /// Returns the number of frames left in the current ramp.
    pub fn frames_remaining(&self) -> u32 {
        self.frames_remaining
    }

    fn at_remaining(&self, frames: u32) -> f32 {
        (f64::from(self.target) - self.step * f64::from(frames)) as f32
    }

    /// Project a ramp without advancing it. Match the renderer's precision at crossings.
    pub fn value_after(self, frames: usize) -> f32 {
        if frames == 0 {
            self.current
        } else if frames >= self.frames_remaining as usize {
            self.target
        } else {
            self.at_remaining(self.frames_remaining - frames as u32)
        }
    }

    /// Upper bound on the linear gain from `frames` onward, assuming no
    /// further changes.
    pub fn upper_bound_after(self, frames: usize) -> f32 {
        if self.current <= self.target {
            self.target
        } else {
            self.value_after(frames).max(self.target)
        }
    }
}

fn config_ms_to_frames(sample_rate: u32, ms: f32) -> u32 {
    if ms <= 0.0 || sample_rate == 0 {
        return 0;
    }
    ((ms as f64 / 1000.0) * sample_rate as f64).round().max(1.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramps_linearly_and_reaches_target() {
        let mut value = SmoothedValue::new(0.0, 1000, 10.0);
        value.set_target(1.0);
        assert_eq!(value.frames_remaining(), 10);
        let mut last = 0.0;
        for _ in 0..10 {
            last = value.next();
        }
        assert!((last - 1.0).abs() < 1e-6);
        assert!(!value.is_smoothing());
        assert_eq!(value.next(), 1.0);
    }

    #[test]
    fn retarget_starts_from_current() {
        let mut value = SmoothedValue::new(0.0, 1000, 10.0);
        value.set_target(1.0);
        for _ in 0..5 {
            value.next();
        }
        let mid = value.current();
        assert!((mid - 0.5).abs() < 1e-5);
        value.set_target(0.0);
        assert_eq!(value.frames_remaining(), 10);
        for _ in 0..10 {
            value.next();
        }
        assert_eq!(value.current(), 0.0);
    }

    #[test]
    fn short_shallow_fades_match_projection_and_do_not_overshoot() {
        for (start, end) in [(1., 0.999), (0.999, 1.)] {
            let mut ramp = SmoothedValue::new(start, 48_000, 40.);
            ramp.set_target(end);
            let initial = ramp;
            let mut previous = start;
            for frame in 1..=1920 {
                let next = ramp.next();
                assert_eq!(initial.value_after(frame), next);
                assert!((previous.min(end)..=previous.max(end)).contains(&next));
                previous = next;
            }
            assert_eq!(previous, end);
        }
    }

    #[test]
    fn minute_ramp_advances_even_when_each_increment_rounds_to_zero() {
        let mut gain = SmoothedValue::new(1., 48_000, 60_000.);
        gain.set_target(0.999);
        let halfway = 1_440_000;
        let predicted = gain.upper_bound_after(halfway);
        gain.set_smoothing_ms(5.);
        for _ in 0..halfway {
            gain.next();
        }
        assert_eq!(gain.current(), predicted);
        assert!((gain.current() - 0.9995).abs() <= f32::EPSILON);
        for _ in 0..halfway {
            gain.next();
        }
        assert_eq!(gain.current(), 0.999);
        gain.set_target(1.);
        assert_eq!(gain.frames_remaining(), 240);
    }
}
