/// Directional rendering preference for a positioned voice.
///
/// Global Off and non-positioned playback always bypass headphone rendering.
/// All binaural profiles share the same priority limit. HRTF quality controls
/// how often movement can retarget the FIR, never its length or its samples.
/// A global parametric model supplies the fallback when no bank is installed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum SpatialProfile {
    /// Full updates until adaptive pressure reduces the voice limit.
    #[default]
    Auto = 0,
    /// Preserve the normal stereo pan without using a binaural slot.
    Pan = 1,
    /// Prefer the synthetic head model. A custom budget too small for it pans.
    Parametric = 2,
    /// Track motion on a 20 ms grid.
    HrtfLow = 3,
    /// Track motion on a 10 ms grid.
    HrtfMedium = 4,
    /// Follow every change at render span boundaries.
    HrtfHigh = 5,
}

impl SpatialProfile {
    /// Decode the profile numbers shared with the C and Godot adapters.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Auto),
            1 => Some(Self::Pan),
            2 => Some(Self::Parametric),
            3 => Some(Self::HrtfLow),
            4 => Some(Self::HrtfMedium),
            5 => Some(Self::HrtfHigh),
            _ => None,
        }
    }

    pub(super) fn uses_slot(self, parametric_allowed: bool) -> bool {
        self != Self::Pan && (self != Self::Parametric || parametric_allowed)
    }

    // Stagger refreshes across real slots. Refer to absolute audio frames so
    // tiny host buffers and internal scheduling splits don't increase the rate.
    pub(super) fn next_refresh(self, now: u64, index: usize, rate: u32) -> u64 {
        let hz = match self {
            Self::HrtfLow => 50,
            Self::HrtfMedium => 100,
            _ => return now,
        };
        let period = u64::from(rate.div_ceil(hz));
        let phase = (u64::from((index as u32).wrapping_mul(0x9e37_79b9)) * period) >> 32;
        now.saturating_add(period - (now % period + phase) % period)
    }
}

#[cfg(test)]
mod tests {
    use super::SpatialProfile::*;
    use crate::binaural::Adaptive;

    #[test]
    fn automatic_quality_uses_the_existing_pressure_and_recovery_hysteresis() {
        let mut policy = Adaptive::new(8, 128, 60);
        let mut limit = 128;
        for expected in [
            HrtfHigh, HrtfMedium, HrtfMedium, HrtfMedium, HrtfMedium, HrtfLow,
        ] {
            policy.peak_demand = 128;
            policy.observe(480, 48000, 0.008, &mut limit);
            assert_eq!(policy.profile(limit), expected);
        }
        for i in 0..500 {
            policy.peak_demand = 8;
            policy.observe(480, 48000, 0.002, &mut limit);
            if i < 49 {
                assert_eq!(limit, 54);
            }
        }
        assert_eq!(limit, 128);
        assert_eq!(policy.profile(limit), HrtfHigh);
    }

    #[test]
    fn refreshes_spread_evenly_across_128_simultaneous_voices() {
        for (profile, count) in [(HrtfLow, 4), (HrtfMedium, 2)] {
            for rate in [44100, 48000] {
                let mut phases = [0usize; 4];
                for index in 0..128 {
                    let next = profile.next_refresh(0, index, rate);
                    phases[((next - 1) * 200 / u64::from(rate)) as usize] += 1;
                }
                assert!(
                    phases[..count]
                        .iter()
                        .all(|&n| n.abs_diff(128 / count) <= 2),
                    "{phases:?}"
                );
            }
        }
    }
}
