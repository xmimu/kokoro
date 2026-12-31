//! Optional feedback for realtime rendering. The policy is driven by audio
//! frames, so tiny host blocks and internal voice splits don't accelerate it.

/// Latest completed render block. The limit applies to the next block, not
/// to convolution tails or ongoing crossfades. All fields are zero when off.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BinauralStats {
    pub voice_limit: u32,
    /// Configured percentage of a block period. Zero for fixed limits.
    pub target_percent: u8,
    /// Time spent inside the mixer per thousand units of audio time, last
    /// completed measurement window. Zero for fixed limits.
    pub render_permille: u16,
}

impl BinauralStats {
    pub(crate) fn pack(self) -> u64 {
        (u64::from(self.voice_limit) << 32)
            | (u64::from(self.target_percent) << 16)
            | u64::from(self.render_permille)
    }

    pub(crate) fn unpack(value: u64) -> Self {
        Self {
            voice_limit: (value >> 32) as u32,
            target_percent: (value >> 16) as u8,
            render_permille: value as u16,
        }
    }
}

pub(crate) struct Adaptive {
    floor: usize,
    ceiling: usize,
    pub target: u8,
    pub load: u16,
    frames: u64,
    elapsed: f64,
    pub peak_demand: usize,
    hot: bool,
    cool_frames: u64,
}

impl Adaptive {
    pub fn new(floor: usize, ceiling: usize, target: u8) -> Self {
        Self {
            floor,
            ceiling,
            target,
            load: 0,
            frames: 0,
            elapsed: 0.,
            peak_demand: 0,
            hot: false,
            cool_frames: 0,
        }
    }

    // The existing two-window attack and half-second recovery also govern
    // automatic pose quality. The configured minimum remains usable at full
    // quality when the host requests a fixed range (floor == ceiling).
    pub(super) fn profile(&self, limit: usize) -> super::SpatialProfile {
        use super::SpatialProfile;
        if limit >= self.ceiling {
            SpatialProfile::HrtfHigh
        } else if limit <= self.ceiling / 2 {
            SpatialProfile::HrtfLow
        } else {
            SpatialProfile::HrtfMedium
        }
    }

    // An offline render interrupts both the measurement and the hysteresis.
    // Preserve the selected limit, but never join two disjoint live runs.
    pub fn reset_window(&mut self) {
        *self = Self::new(self.floor, self.ceiling, self.target);
    }

    pub fn observe(&mut self, frames: usize, rate: u32, seconds: f64, limit: &mut usize) {
        self.frames += frames as u64;
        self.elapsed += seconds;
        // Combine complete blocks for at least 10 ms before making a decision.
        if self.frames * 100 < u64::from(rate) {
            return;
        }
        let frames = std::mem::take(&mut self.frames);
        let elapsed = std::mem::take(&mut self.elapsed);
        let demand = std::mem::take(&mut self.peak_demand);
        self.load = (elapsed * f64::from(rate) * 1000. / frames as f64).round() as u16;
        let target = u16::from(self.target) * 10;
        if self.load > target && demand > self.floor {
            self.cool_frames = 0;
            if self.hot {
                // Skip unused headroom when only a fraction of the configured
                // slots are active. Two hot windows reject isolated preemption.
                let active = demand.min(*limit);
                *limit = self.floor.max(active - active.div_ceil(4));
                self.hot = false;
            } else {
                self.hot = true;
            }
        } else {
            self.hot = false;
            if self.load <= target * 7 / 10 && *limit < self.ceiling {
                self.cool_frames += frames;
                if self.cool_frames * 2 >= u64::from(rate) {
                    *limit = self.ceiling.min(limit.saturating_add(limit.div_ceil(8)));
                    self.cool_frames = 0;
                }
            } else {
                self.cool_frames = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_windows_ignore_isolated_spikes_and_recover_slowly() {
        for rate in [44100, 48000, 96000, 192000] {
            let mut policy = Adaptive::new(8, 128, 60);
            let mut limit = 128;
            let mut step = |ms: u32, percent: u32| {
                let frames = (rate / 100) as usize;
                for _ in 0..ms / 10 {
                    for n in [1, frames - 1] {
                        policy.peak_demand = 32;
                        policy.observe(
                            n,
                            rate,
                            n as f64 / rate as f64 * percent as f64 / 100.,
                            &mut limit,
                        );
                    }
                }
                limit
            };
            assert_eq!(step(10, 110), 128);
            assert_eq!(step(10, 50), 128);
            assert_eq!(step(20, 75), 24);
            assert_eq!(step(100, 80), 8);
            assert_eq!(step(490, 30), 8);
            assert_eq!(step(10, 43), 8);
            assert_eq!(step(490, 42), 8);
            assert_eq!(step(10, 42), 9);
            assert_eq!(step(20000, 10), 128);
        }
    }

    #[test]
    fn offline_gap_breaks_both_hot_and_cool_streaks() {
        let mut policy = Adaptive::new(4, 16, 60);
        let mut limit = 12;
        policy.peak_demand = 12;
        policy.observe(480, 48000, 0.01, &mut limit);
        policy.observe(479, 48000, 0.01, &mut limit);
        policy.reset_window();
        assert_eq!(policy.load, 0);
        policy.peak_demand = 12;
        policy.observe(1, 48000, 0., &mut limit);
        assert_eq!(policy.load, 0);
        policy.observe(479, 48000, 0.01, &mut limit);
        assert_eq!(limit, 12);
        for _ in 0..49 {
            policy.observe(480, 48000, 0.003, &mut limit);
        }
        policy.reset_window();
        policy.observe(480, 48000, 0.003, &mut limit);
        assert_eq!(limit, 12);
    }

    #[test]
    fn idle_overload_does_not_demote_unrelated_future_voices() {
        let mut policy = Adaptive::new(4, 16, 60);
        let mut limit = 16;
        for _ in 0..20 {
            policy.observe(480, 48000, 0.02, &mut limit);
        }
        assert_eq!(limit, 16);
        let stats = BinauralStats {
            voice_limit: u32::MAX,
            target_percent: 90,
            render_permille: u16::MAX,
        };
        assert_eq!(BinauralStats::unpack(stats.pack()), stats);
    }
}
