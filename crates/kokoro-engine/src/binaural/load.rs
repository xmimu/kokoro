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
    still_frames: u64,
    motion_onset: bool,
    previous: usize,
    floor: usize,
    pub(super) ceiling: usize,
    pub target: u8,
    pub load: u16,
    frames: u64,
    elapsed: f64,
    pub peak_demand: usize,
    hot_windows: u32,
    cool_frames: u64,
}

impl Adaptive {
    pub fn new(floor: usize, ceiling: usize, target: u8) -> Self {
        Self {
            still_frames: 0,
            motion_onset: false,
            previous: 0,
            floor,
            ceiling,
            target,
            load: 0,
            frames: 0,
            elapsed: 0.,
            peak_demand: 0,
            hot_windows: 0,
            cool_frames: 0,
        }
    }

    // Count changed coordinates, not repeated stationary host submissions.
    // A fragmented render span cannot trigger this twice in one host block.
    pub fn poses(&mut self, changed: usize, frames: usize, rate: u32) {
        if changed >= 48 {
            self.motion_onset = self.still_frames >= u64::from(rate) / 4;
            self.still_frames = 0;
        } else {
            self.still_frames = self.still_frames.saturating_add(frames as u64);
        }
    }

    // Reserve pose-refresh headroom before the first timed window on
    // large demand jumps. Feedback can then probe above this initial limit.
    pub fn demand(&mut self, n: usize, limit: &mut usize) {
        let onset = std::mem::take(&mut self.motion_onset);
        if n >= 64 && (onset || n >= self.previous.saturating_add(48)) && self.target < 50 {
            // Reserve ten percentage points for the non-HRTF mix and
            // initially allow two moving voices per remaining point.
            let seed = 2 * usize::from(self.target.saturating_sub(10));
            *limit = (*limit).min(seed.max(self.floor));
            self.cool_frames = 0;
            self.hot_windows = 0;
        }
        self.previous = n;
        self.peak_demand = self.peak_demand.max(n);
    }
    // Sustained and intermittent pressure and half-second recovery also govern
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
    // Admission restores the configured ceiling before the first offline span.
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
        // Pose refreshes may alternate with cheap blocks. A sliding mask
        // catches recurring spikes without treating one preemption as load.
        // Never carry observations across an idle period or a quota change.
        if demand <= self.floor {
            self.hot_windows = 0;
        }
        let hot = self.load > target && demand > self.floor;
        self.hot_windows = (self.hot_windows << 1) | u32::from(hot);
        if hot {
            self.cool_frames = 0;
            let sustained = self.hot_windows & 3 == 3;
            if sustained || self.hot_windows.count_ones() >= 3 {
                let active = demand.min(*limit);
                let divisor = if sustained { 4 } else { 8 };
                *limit = self.floor.max(active - active.div_ceil(divisor));
                self.hot_windows = 0;
            }
        } else {
            if self.load <= target * 7 / 10 && *limit < self.ceiling {
                self.cool_frames += frames;
                if self.cool_frames * 2 >= u64::from(rate) {
                    *limit = self.ceiling.min(limit.saturating_add(limit.div_ceil(8)));
                    self.cool_frames = 0;
                    self.hot_windows = 0;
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
    fn intermittent_motion_pressure_expires_and_does_not_reuse_old_spikes() {
        let mut policy = Adaptive::new(8, 128, 25);
        let mut limit = 128;
        let mut window = |demand, load: u16| {
            policy.peak_demand = demand;
            policy.observe(
                512,
                48000,
                512. / 48000. * f64::from(load) / 1000.,
                &mut limit,
            );
            assert_eq!(policy.load, load);
            limit
        };
        for i in 0..65 {
            let load = if i % 32 == 0 { 275 } else { 230 };
            assert_eq!(window(128, load), 128);
        }
        for _ in 0..2 {
            assert_eq!(window(128, 230), 128);
            assert_eq!(window(128, 265), 128);
            assert_eq!(window(8, 260), 128);
        }
        for i in 0..31 {
            assert_eq!(window(128, if i == 0 || i == 16 { 270 } else { 220 }), 128);
        }
        assert_eq!(window(128, 260), 112);
        assert_eq!(window(128, 265), 112);
        assert_eq!(window(128, 265), 84);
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

#[test]
fn burst_reserves_headroom_and_can_recover() {
    for (target, seed) in [(25, 30), (60, 128)] {
        let mut p = Adaptive::new(8, 128, target);
        let mut limit = 128;
        for n in [128, 8, 128] {
            p.demand(n, &mut limit);
            assert_eq!(limit, seed);
            if n == 8 {
                limit = 128;
            }
        }
        for _ in 0..50 {
            p.demand(128, &mut limit);
            p.observe(480, 48000, 0.001, &mut limit);
        }
        assert_eq!(limit, if target == 25 { 34 } else { 128 });
    }
}

#[test]
fn unchanged_voice_count_still_responds_to_mass_motion_after_rest() {
    let mut p = Adaptive::new(8, 128, 25);
    let mut limit = 128;
    p.demand(128, &mut limit);
    for _ in 0..50 {
        p.poses(0, 480, 48000);
        p.demand(128, &mut limit);
        p.observe(480, 48000, 0.001, &mut limit);
    }
    assert_eq!(limit, 34);
    p.poses(128, 480, 48000);
    p.demand(128, &mut limit);
    assert_eq!(limit, 30);
    for _ in 0..50 {
        p.poses(128, 480, 48000);
        p.demand(128, &mut limit);
        p.observe(480, 48000, 0.001, &mut limit);
    }
    assert_eq!(limit, 34);
}
