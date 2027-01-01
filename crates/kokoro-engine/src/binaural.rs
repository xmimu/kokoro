//! Fixed-memory direct FIR, shared by the synthetic and measured models.
mod load;
mod profile;
use crate::{EngineConfig, spatial::Direction, voice::Voice};
use kokoro_dsp::SmoothedValue;
use kokoro_spatial::{BinauralMode, MAX_HRIR_TAPS, MAX_LISTENERS};
use kokoro_types::VoiceHandle;
pub(crate) use load::Adaptive;
pub use load::BinauralStats;
pub use profile::SpatialProfile;

/// Default maximum of real slots times stereo FIR tap pairs per frame.
pub const DEFAULT_BINAURAL_TAP_BUDGET: usize = 32_768;

pub(crate) const FIR_GROUP: usize = 16;

// Use native fused operations where available. On other targets mul_add
// may require an out-of-line software implementation per sample.
#[inline(always)]
fn multiply_add(x: f32, tap: f32, sum: f32) -> f32 {
    if cfg!(any(target_arch = "aarch64", target_feature = "fma")) {
        x.mul_add(tap, sum)
    } else {
        x * tap + sum
    }
}

type Kernel = [[f32; 2]; MAX_HRIR_TAPS];
type Directions = [Direction; MAX_LISTENERS];

/// The pool belongs to physical slots, not logical or scheduled voices.
/// It is allocated and charged before publication and retired as one item.
pub(crate) struct PreparedBinaural {
    mode: BinauralMode,
    limit: usize,
    parametric_allowed: bool,
    pub adaptive: Option<Adaptive>,
    slots: Box<[Convolver]>,
    pub bytes: usize,
    pub disabling: bool,
    rate: u32,
}

impl PreparedBinaural {
    pub fn resident_bytes(mode: &BinauralMode, slots: usize) -> usize {
        let bank = match mode {
            BinauralMode::Hrir(bank) => bank.resident_bytes(),
            _ => 0,
        };
        slots
            .saturating_mul(size_of::<Convolver>())
            .saturating_add(bank)
    }

    pub fn new(
        mode: BinauralMode,
        config: &EngineConfig,
        bytes: usize,
        limit: usize,
        parametric_allowed: bool,
    ) -> Self {
        let rate = config.audio.sample_rate;
        let slots = (0..config.max_voices)
            .map(|_| Convolver::new(rate))
            .collect();
        Self {
            mode,
            limit,
            parametric_allowed,
            adaptive: None,
            slots,
            bytes,
            disabling: false,
            rate,
        }
    }

    pub fn inherit(&mut self, old: &mut Self) {
        // Preserve history and the current interpolated kernel across a live
        // model change. The old bank can retire immediately: taps are copied.
        std::mem::swap(&mut self.slots, &mut old.slots);
        for slot in &mut self.slots {
            slot.paths = None;
            slot.overflow = false;
            slot.admission = Admission::default();
        }
    }

    pub fn can_retire(&self, voices: &[Voice]) -> bool {
        self.disabling
            && !self
                .slots
                .iter()
                .zip(voices)
                .any(|(slot, v)| v.active && v.handle == slot.owner && slot.blend.current() > 0.)
    }

    pub fn convolver_for(&self, index: usize, handle: VoiceHandle) -> Option<&Convolver> {
        let slot = &self.slots[index];
        (slot.owner == handle).then_some(slot)
    }

    pub fn finish_block(
        &mut self,
        frames: usize,
        start: Option<std::time::Instant>,
    ) -> BinauralStats {
        if self.disabling {
            return BinauralStats::default();
        }
        let mut stats = BinauralStats::default();
        if let Some(policy) = &mut self.adaptive {
            if let Some(start) = start {
                policy.observe(
                    frames,
                    self.rate,
                    start.elapsed().as_secs_f64(),
                    &mut self.limit,
                );
            } else {
                policy.reset_window();
            }
            stats.target_percent = policy.target;
            stats.render_permille = policy.load;
        }
        stats.voice_limit = self.limit.min(self.slots.len()) as u32;
        stats
    }

    // One bounded histogram per render span. No sorting or heap allocation.
    pub fn select(&mut self, voices: &[Voice], frames: usize, realtime: bool) {
        if self.disabling || (self.adaptive.is_none() && self.limit >= self.slots.len()) {
            return;
        }
        // Staged starts and virtual voices occupy the suffix of this slice.
        // Their priorities must not take slots from audible voices.
        let voices = &voices[..self.slots.len()];
        let eligible = |v: &Voice| {
            v.active
                && v.spatial_enabled
                && v.spatial_profile.uses_slot(self.parametric_allowed)
                && !v.is_draining()
                && v.ready_to_render()
        };
        // Twice the priority leaves an odd rank for incumbents. One extra
        // point needs 50 ms of sustained advantage, two win immediately.
        let threshold = self.rate.div_ceil(20);
        let mut counts = [0usize; 514];
        let mut demand = 0;
        for (slot, v) in self.slots.iter_mut().zip(voices) {
            let state = &mut slot.admission;
            if !eligible(v) {
                *state = Admission::default();
                continue;
            }
            if state.handle != Some(v.handle) {
                *state = Admission {
                    handle: Some(v.handle),
                    ..Default::default()
                };
            }
            let bonus = if state.retained {
                3
            } else if state.waited >= threshold {
                2
            } else {
                0
            };
            state.rank = 2 * usize::from(v.priority) + bonus;
            counts[state.rank] += 1;
            demand += 1;
        }
        if let Some(policy) = &mut self.adaptive {
            if realtime {
                policy.demand(demand, &mut self.limit);
            } else {
                // Resolve Auto at full quality before rendering even the first
                // offline span after a live pressure event.
                self.limit = policy.ceiling;
            }
        }
        let mut remaining = self.limit;
        let mut cutoff = 0;
        for (rank, n) in counts.iter_mut().enumerate().rev() {
            *n = (*n).min(remaining);
            remaining -= *n;
            if *n != 0 {
                cutoff = rank;
            }
        }
        for slot in &mut self.slots {
            let state = &mut slot.admission;
            if state.handle.is_none() {
                continue;
            }
            let quota = &mut counts[state.rank];
            slot.overflow = *quota == 0;
            *quota = quota.saturating_sub(1);
            state.retained = !slot.overflow;
            state.waited = if slot.overflow && state.rank + 1 == cutoff && state.waited < threshold
            {
                state.waited.saturating_add(frames as u32)
            } else {
                0
            };
        }
    }

    pub fn enabled(&self, index: usize, profile: SpatialProfile) -> bool {
        !self.disabling && profile.uses_slot(self.parametric_allowed) && !self.slots[index].overflow
    }

    pub(crate) fn selection(
        &self,
        index: usize,
        requested: SpatialProfile,
    ) -> (SpatialProfile, crate::SpatialReason) {
        use crate::SpatialReason::*;
        use SpatialProfile::*;
        if self.disabling {
            return (Pan, Disabled);
        }
        if !requested.uses_slot(self.parametric_allowed) {
            return (Pan, TapBudget);
        }
        if self.slots[index].overflow {
            return (Pan, VoiceBudget);
        }
        let selected = self.resolve(requested);
        let reason = if selected == Parametric && requested != Parametric {
            ParametricBank
        } else if requested == Auto && selected != HrtfHigh {
            Adaptive
        } else {
            Requested
        };
        (selected, reason)
    }
    fn resolve(&self, profile: SpatialProfile) -> SpatialProfile {
        if matches!(self.mode, BinauralMode::Parametric) {
            return SpatialProfile::Parametric;
        }
        match profile {
            SpatialProfile::Auto => self
                .adaptive
                .as_ref()
                .map_or(SpatialProfile::HrtfHigh, |policy| {
                    policy.profile(self.limit)
                }),
            other => other,
        }
    }

    pub fn prepare(
        &mut self,
        index: usize,
        voice: &Voice,
        paths: Directions,
        reset: bool,
        first: bool,
        now: u64,
    ) -> Option<&mut Convolver> {
        if !voice.spatial_enabled {
            return None;
        }
        let bypass = !self.enabled(index, voice.spatial_profile);
        let profile = self.resolve(voice.spatial_profile);
        let slot = &mut self.slots[index];
        let new_owner = slot.owner != voice.handle || reset;
        if voice.is_draining() && !self.disabling {
            // No new input: preserve the already scheduled FIR tail, even if
            // the host changes the voice preference after EOF.
            return (!new_owner && slot.blend.upper_bound_after(0) > 0.).then_some(slot);
        }
        if new_owner {
            if voice.is_draining() {
                slot.owner = VoiceHandle(0);
                return None;
            }
            slot.owner = voice.handle;
            slot.history.fill(0.);
            slot.cursor = 0;
            slot.paths = None;
            slot.len = 0;
            slot.remaining = 0;
            // At a true onset or seek, silence before the input is correct.
            // When enabling a pool mid-stream the missing past is unknown.
            slot.valid = if first || reset { MAX_HRIR_TAPS } else { 0 };
            slot.blend
                .set_immediate(if !bypass && (first || reset) { 1. } else { 0. });
        }
        if bypass {
            // Continue writing mono history while panned; no convolution.
            // Re-admission during a fade must pick up the latest pose.
            slot.paths = None;
            slot.blend.set_target(0.);
        } else {
            slot.blend.set_target(1.);
            if slot.needs_update(profile, &paths, now) {
                slot.profile = profile;
                slot.next_refresh = profile.next_refresh(now, index, self.rate);
                slot.paths = Some(paths);
                let mode = if profile == SpatialProfile::Parametric {
                    &BinauralMode::Parametric
                } else {
                    &self.mode
                };
                let mut impulse = [[0.; 2]; MAX_HRIR_TAPS];
                let mut len = 0;
                for path in paths {
                    if path.weight > 0. {
                        len = len.max(mode.add_response(
                            self.rate,
                            path.local,
                            path.weight,
                            &mut impulse,
                        ));
                    }
                }
                // Keep the old direction during a fade to total occlusion.
                // If the source started silent, install its first audible
                // response immediately: the distance ramp already fades it in.
                if len != 0 || new_owner {
                    slot.retarget(impulse, len, new_owner || slot.len == 0, self.rate);
                }
            }
        }
        Some(slot)
    }
}

#[derive(Default)]
struct Admission {
    handle: Option<VoiceHandle>,
    rank: usize,
    waited: u32,
    retained: bool,
}

pub(crate) struct Convolver {
    admission: Admission,
    owner: VoiceHandle,
    overflow: bool,
    profile: SpatialProfile,
    next_refresh: u64,
    paths: Option<Directions>,
    history: [f32; 2 * MAX_HRIR_TAPS],
    cursor: usize,
    valid: usize,
    current: Kernel,
    target: Kernel,
    len: usize,
    target_len: usize,
    remaining: u32,
    blend: SmoothedValue,
}

impl Convolver {
    fn new(rate: u32) -> Self {
        Self {
            admission: Admission::default(),
            owner: VoiceHandle(0),
            overflow: false,
            profile: SpatialProfile::Auto,
            next_refresh: 0,
            paths: None,
            history: [0.; 2 * MAX_HRIR_TAPS],
            cursor: 0,
            valid: 0,
            current: [[0.; 2]; MAX_HRIR_TAPS],
            target: [[0.; 2]; MAX_HRIR_TAPS],
            len: 0,
            target_len: 0,
            remaining: 0,
            blend: SmoothedValue::new(0., rate, 5.),
        }
    }

    fn needs_update(&self, profile: SpatialProfile, paths: &Directions, now: u64) -> bool {
        let Some(previous) = &self.paths else {
            return true;
        };
        if profile != self.profile {
            return true;
        }
        if previous == paths {
            return false;
        }
        if self.len == 0 || now >= self.next_refresh {
            return true;
        }
        // Even the lowest tier must react immediately to a head snap, a new
        // audible listener, or a major redistribution of split-screen power.
        previous.iter().zip(paths).any(|(old, new)| {
            if (old.weight - new.weight).abs() >= 0.25 {
                return true;
            }
            if new.weight == 0. {
                return false;
            }
            let [a, b, c] = old.local;
            let [x, y, z] = new.local;
            old.weight == 0. || a * x + b * y + c * z < 0.866_025_4 // cos(30°)
        })
    }

    fn retarget(&mut self, impulse: Kernel, len: usize, immediate: bool, rate: u32) {
        if !immediate && self.target_len == len && self.target[..len] == impulse[..len] {
            return;
        }
        self.target = impulse;
        self.target_len = len;
        if immediate {
            self.current = impulse;
            self.len = len;
            self.remaining = 0;
        } else {
            self.len = self.len.max(len);
            self.remaining = kokoro_types::ms_to_frames(rate, 5.).max(1) as u32;
        }
    }

    pub fn tail_frames(&self) -> usize {
        if self.blend.upper_bound_after(0) == 0. {
            0
        } else {
            self.len.saturating_sub(1)
        }
    }

    pub fn fully_panned(&self) -> bool {
        self.blend.current() == 0. && !self.blend.is_smoothing()
    }
    /// Clock the bypassed FIR without touching the kernel. The history is
    /// still the pre-pan mono signal, including its independent distance ramp.
    pub fn remember_pan(
        &mut self,
        left: &[f32],
        right: &[f32],
        gain: f32,
        direct: &mut SmoothedValue,
    ) {
        debug_assert!(self.fully_panned());
        self.len = 0;
        self.remaining = 0;
        self.valid = (self.valid + left.len()).min(MAX_HRIR_TAPS);
        let mut cursor = self.cursor;
        for (&l, &r) in left.iter().zip(right) {
            let mono = (l + r) * 0.5 * gain * direct.next();
            cursor = (cursor + MAX_HRIR_TAPS - 1) % MAX_HRIR_TAPS;
            self.history[cursor] = mono;
            self.history[cursor + MAX_HRIR_TAPS] = mono;
        }
        self.cursor = cursor;
    }

    // A mirrored ring can retain the previous window plus the next 16
    // samples iff there are at least 15 unused taps. Panned voices, short
    // kernels and fades to/from pan stay on the scalar path.
    pub fn can_group(&self) -> bool {
        self.valid == MAX_HRIR_TAPS
            && !self.blend.is_smoothing()
            && self.blend.current() == 1.
            && (32..=MAX_HRIR_TAPS + 1 - FIR_GROUP).contains(&self.len)
    }

    #[inline]
    pub fn group(&mut self, mono: [f32; FIR_GROUP], left: &mut [f32], right: &mut [f32]) {
        for x in mono {
            self.cursor = (self.cursor + MAX_HRIR_TAPS - 1) % MAX_HRIR_TAPS;
            self.history[self.cursor] = x;
            self.history[self.cursor + MAX_HRIR_TAPS] = x;
        }
        if self.remaining > 0 {
            self.filter_group::<true>(left, right);
            let t = FIR_GROUP as f32 / self.remaining as f32;
            self.remaining = self.remaining.saturating_sub(FIR_GROUP as u32);
            if self.remaining == 0 {
                self.current[..self.len].copy_from_slice(&self.target[..self.len]);
                self.len = self.target_len;
            } else {
                for (h, goal) in self.current[..self.len].iter_mut().zip(&self.target) {
                    h[0] += (goal[0] - h[0]) * t;
                    h[1] += (goal[1] - h[1]) * t;
                }
            }
        } else {
            self.filter_group::<false>(left, right);
        }
    }

    // Convolution is linear. Compute the two endpoint responses for 16
    // overlapping windows together, then blend each output at the original
    // 5 ms ramp position. Commit the reached kernel before a new pose can
    // arrive. The static path computes only one response.
    #[inline(always)]
    fn filter_group<const MOVING: bool>(&self, left: &mut [f32], right: &mut [f32]) {
        let mut l = [0.; FIR_GROUP];
        let mut r = [0.; FIR_GROUP];
        let mut u = [0.; FIR_GROUP];
        let mut v = [0.; FIR_GROUP];
        let history = &self.history[self.cursor..self.cursor + self.len + FIR_GROUP - 1];
        for ((x, a), b) in history
            .windows(FIR_GROUP)
            .zip(&self.current)
            .zip(&self.target)
        {
            for i in 0..FIR_GROUP {
                l[i] = multiply_add(x[i], a[0], l[i]);
                r[i] = multiply_add(x[i], a[1], r[i]);
                if MOVING {
                    u[i] = multiply_add(x[i], b[0], u[i]);
                    v[i] = multiply_add(x[i], b[1], v[i]);
                }
            }
        }
        for i in 0..FIR_GROUP {
            let j = FIR_GROUP - 1 - i;
            if MOVING {
                let t = ((i + 1) as f32 / self.remaining as f32).min(1.);
                left[i] = l[j] * (1. - t) + u[j] * t;
                right[i] = r[j] * (1. - t) + v[j] * t;
            } else {
                left[i] = l[j];
                right[i] = r[j];
            }
        }
    }
    pub fn sample(&mut self, input: f32, dry: [f32; 2]) -> [f32; 2] {
        self.cursor = (self.cursor + MAX_HRIR_TAPS - 1) % MAX_HRIR_TAPS;
        // Mirror the ring so every FIR reads one contiguous window. No
        // wrap-dependent tail loop or change in accumulation order.
        self.history[self.cursor] = input;
        self.history[self.cursor + MAX_HRIR_TAPS] = input;
        if self.valid < MAX_HRIR_TAPS {
            self.valid += 1;
            if self.valid < self.len && self.blend.current() == 0. {
                // A newly enabled pool must collect enough input before
                // fading away the dry signal, even for a 256-tap pure delay.
                return dry;
            }
        }
        let blend = self.blend.next();
        if blend == 0. {
            self.len = 0;
            self.remaining = 0;
            return dry;
        }
        // Interpolate the kernel itself, so a transition still needs just one
        // convolution. Mid-ramp updates continue from the last audible state.
        if self.remaining > 0 {
            if self.remaining == 1 {
                self.current[..self.len].copy_from_slice(&self.target[..self.len]);
                self.len = self.target_len;
            } else {
                let t = 1. / self.remaining as f32;
                for (h, goal) in self.current[..self.len].iter_mut().zip(&self.target) {
                    h[0] += (goal[0] - h[0]) * t;
                    h[1] += (goal[1] - h[1]) * t;
                }
            }
            self.remaining -= 1;
        }
        let samples = &self.history[self.cursor..self.cursor + self.len];
        let (blocks, rest) = self.current[..self.len].as_chunks::<4>();
        let (inputs, remaining) = samples.as_chunks::<4>();
        let mut lanes = [[0.; 2]; 4];
        for (block, x) in blocks.iter().zip(inputs) {
            for i in 0..4 {
                for ear in 0..2 {
                    lanes[i][ear] += x[i] * block[i][ear];
                }
            }
        }
        for (tap, x) in rest.iter().zip(remaining) {
            for ear in 0..2 {
                lanes[0][ear] += x * tap[ear];
            }
        }
        let out: [f32; 2] =
            std::array::from_fn(|c| (lanes[0][c] + lanes[1][c]) + (lanes[2][c] + lanes[3][c]));
        if blend == 1. {
            return out;
        }
        std::array::from_fn(|ch| dry[ch] + (out[ch] - dry[ch]) * blend)
    }
}

/// One bounded low-pass state per ear; an unfiltered path is an exact bypass.
pub(crate) struct OcclusionFilter {
    bands: [[SmoothedValue; 3]; 2],
    split: [f32; 2],
    memory: [[f32; 2]; 2],
    active: bool,
    poles: [SmoothedValue; 2],
    last: [f32; 2],
}

impl OcclusionFilter {
    pub fn new(rate: u32) -> Self {
        Self {
            bands: [[SmoothedValue::new(1., rate, 5.); 3]; 2],
            split: [400f32, 4000.].map(|hz| {
                let w = (std::f32::consts::PI * hz.min(rate as f32 * 0.45) / rate as f32).tan();
                w / (1. + w)
            }),
            memory: [[0.; 2]; 2],
            active: false,
            poles: [SmoothedValue::new(0., rate, 5.); 2],
            last: [0.; 2],
        }
    }

    pub fn prepare(&mut self, poles: [f32; 2], bands: [[f32; 3]; 2], reset: bool) {
        if reset || !self.active {
            self.memory = [[0.; 2]; 2];
        }
        self.active = false;
        for (ramp, gain) in self
            .bands
            .iter_mut()
            .flatten()
            .zip(bands.into_iter().flatten())
        {
            if reset {
                ramp.set_immediate(gain)
            } else {
                ramp.set_target(gain)
            }
            self.active |= gain != 1. || ramp.is_smoothing();
        }
        if reset {
            self.last = [0.; 2];
        }
        for (p, value) in self.poles.iter_mut().zip(poles) {
            if reset {
                p.set_immediate(value);
            } else {
                p.set_target(value);
            }
        }
    }

    pub fn bypassed(&self) -> bool {
        !self.active
            && self
                .poles
                .iter()
                .all(|p| p.current() == 0. && !p.is_smoothing())
    }
    pub fn remember_dry(&mut self, last: [f32; 2]) {
        self.last = last;
    }

    pub fn sample(&mut self, input: [f32; 2]) -> [f32; 2] {
        for (ch, x) in input.into_iter().enumerate() {
            let pole = self.poles[ch].next();
            self.last[ch] = if pole == 0. {
                x
            } else {
                (1. - pole) * x + pole * self.last[ch]
            };
        }
        if !self.active {
            return self.last;
        }
        let mut out = self.last;
        for (ch, y) in out.iter_mut().enumerate() {
            let mut split = [0.; 2];
            for ((state, alpha), value) in
                self.memory[ch].iter_mut().zip(self.split).zip(&mut split)
            {
                let delta = alpha * (*y - *state);
                *value = *state + delta;
                *state = *value + delta;
            }
            let [low, wide] = split;
            let [l, m, h] = self.bands[ch].each_mut().map(SmoothedValue::next);
            // Complementary first-order splits sum to the exact input at unity.
            *y = *y * h + wide * (m - h) + low * (l - m);
        }
        self.active = self
            .bands
            .iter()
            .flatten()
            .any(|g| g.current() != 1. || g.is_smoothing());
        out
    }

    pub fn tail_frames(&self) -> usize {
        let pole = self.poles[0]
            .upper_bound_after(0)
            .max(self.poles[1].upper_bound_after(0));
        let bands = if self.active {
            let pole = self
                .split
                .map(|a| (1. - 2. * a).abs())
                .into_iter()
                .fold(0., f32::max);
            1 + (1e-5f32.ln() / pole.ln()).ceil() as usize
        } else {
            0
        };
        bands
            + if pole == 0. {
                0
            } else {
                (1e-5f32.ln() / pole.ln()).ceil() as usize
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipDefinition, EventDefinition, create_engine, event::RegisteredEvent};
    use kokoro_spatial::{HrirBank, HrirDirection};
    use kokoro_types::{AudioConfig, BusId};
    use std::sync::Arc;

    #[test]
    fn grouped_fir_tracks_scalar_across_wrap_retarget_and_partial_ramps() {
        for rate in [44100, 48000] {
            let mut reference = Convolver::new(rate);
            let mut grouped = Convolver::new(rate);
            let input = |i: usize| (i as f32 * 0.057).sin() * 0.5;
            let impulse = |len: usize, phase: f32| {
                let mut h = [[0.; 2]; MAX_HRIR_TAPS];
                for (i, tap) in h[..len].iter_mut().enumerate() {
                    let (a, b) = (i as f32 * 0.119 + phase).sin_cos();
                    *tap = [a * 0.025, b * 0.025];
                }
                h
            };
            for fir in [&mut reference, &mut grouped] {
                fir.blend.set_immediate(1.);
                fir.retarget(impulse(128, 0.), 128, true, rate);
                assert!(!fir.can_group());
                for i in 0..MAX_HRIR_TAPS + 3 {
                    fir.sample(input(i), [0.; 2]);
                }
            }
            let mut pos = MAX_HRIR_TAPS + 3;
            for (len, groups) in [(128, 2), (166, 6), (241, 19), (32, 21), (128, 18)] {
                for fir in [&mut reference, &mut grouped] {
                    fir.retarget(impulse(len, pos as f32), len, false, rate);
                }
                for _ in 0..groups {
                    assert!(grouped.can_group());
                    let mono = std::array::from_fn(|i| input(pos + i));
                    let (mut l, mut r) = ([0.; FIR_GROUP], [0.; FIR_GROUP]);
                    grouped.group(mono, &mut l, &mut r);
                    for i in 0..FIR_GROUP {
                        let [x, y] = reference.sample(mono[i], [0.; 2]);
                        assert!((l[i] - x).abs().max((r[i] - y).abs()) < 2e-6);
                    }
                    assert_eq!(grouped.cursor, reference.cursor);
                    assert_eq!(grouped.remaining, reference.remaining);
                    assert_eq!(grouped.len, reference.len);
                    if grouped.remaining == 0 {
                        assert_eq!(grouped.current, reference.current);
                    }
                    pos += FIR_GROUP;
                }
                // A sub-block may end part way through a group.
                for _ in 0..7 {
                    let out = grouped.sample(input(pos), [0.; 2]);
                    let expected = reference.sample(input(pos), [0.; 2]);
                    for ch in 0..2 {
                        assert!((out[ch] - expected[ch]).abs() < 2e-6);
                    }
                    pos += 1;
                }
            }
            assert_eq!(grouped.history, reference.history);
            for len in [1, 31, 242, MAX_HRIR_TAPS] {
                grouped.retarget(impulse(len, 1.), len, true, rate);
                assert!(!grouped.can_group());
            }
            grouped.retarget(impulse(128, 0.), 128, true, rate);
            grouped.blend.set_target(0.);
            assert!(!grouped.can_group());
        }
    }

    #[test]
    fn one_point_challenge_requires_continuous_audio_time_and_the_same_voice() {
        let config = EngineConfig::new(AudioConfig::stereo_48k()).with_max_voices(2);
        let mut pool = PreparedBinaural::new(BinauralMode::Parametric, &config, 0, 1, true);
        let mut voices = [Voice::inactive(48000, 0), Voice::inactive(48000, 0)];
        for (i, v) in voices.iter_mut().enumerate() {
            v.active = true;
            v.spatial_enabled = true;
            v.handle = VoiceHandle(i as u64 + 1);
            v.priority = 254;
        }
        let mut check = |voices: &[Voice], frames, winner: usize| {
            pool.select(voices, frames, true);
            for (i, v) in voices.iter().enumerate() {
                assert_eq!(
                    v.active && pool.enabled(i, SpatialProfile::Auto),
                    i == winner
                );
            }
        };
        check(&voices, 1, 0);
        for _ in 0..10 {
            voices[1].priority = 255;
            check(&voices, 2399, 0);
            voices[1].priority = 254;
            check(&voices, 1, 0);
        }
        voices[1].priority = 255;
        check(&voices, 2400, 0);
        voices[1].handle = VoiceHandle(3);
        for _ in 0..2399 {
            check(&voices, 1, 0);
        }
        check(&voices, 1, 0);
        check(&voices, 1, 1);
        voices[1].priority = 254;
        check(&voices, 1, 1);
        voices[1].priority = 252;
        check(&voices, 1, 0);
        voices[0].active = false;
        check(&voices, 1, 1);
        voices[0].priority = 253;
        voices[0].active = true;
        check(&voices, 1, 1);
    }

    #[test]
    fn adaptive_recovery_clears_overflow_and_fades_over_five_ms() {
        let config = EngineConfig::new(AudioConfig::default()).with_max_voices(2);
        let front = [0., 0., -1.];
        let bank = HrirBank::new(
            48000,
            &[HrirDirection {
                direction: front,
                left: &[1.],
                right: &[0.],
            }],
        )
        .unwrap();
        let mut pool = PreparedBinaural::new(BinauralMode::Hrir(bank), &config, 0, 2, true);
        pool.adaptive = Some(Adaptive::new(1, 2, 60));
        let mut voices = [Voice::inactive(48000, 0), Voice::inactive(48000, 0)];
        for (i, v) in voices.iter_mut().enumerate() {
            v.active = true;
            v.spatial_enabled = true;
            v.handle = VoiceHandle(i as u64 + 1);
            v.priority = i as u8;
        }
        let mut paths = Directions::default();
        paths[0] = Direction {
            local: front,
            weight: 1.,
        };
        let dry = [0., 1.];
        let mut last = pool
            .prepare(0, &voices[0], paths, false, true, 0)
            .unwrap()
            .sample(1., dry);
        assert_eq!(last, [1., 0.]);
        for (windows, seconds, enabled, end) in
            [(2, 0.008, false, dry), (50, 0.002, true, [1., 0.])]
        {
            for _ in 0..windows {
                pool.select(&voices, 480, true);
                pool.adaptive
                    .as_mut()
                    .unwrap()
                    .observe(480, 48000, seconds, &mut pool.limit);
            }
            pool.select(&voices, 480, true);
            assert!(pool.enabled(1, SpatialProfile::Auto));
            assert_eq!(pool.enabled(0, SpatialProfile::Auto), enabled);
            let slot = pool.prepare(0, &voices[0], paths, false, false, 0).unwrap();
            for _ in 0..240 {
                let out = slot.sample(1., dry);
                for ear in 0..2 {
                    assert!((out[ear] - last[ear]).abs() <= 1. / 240. + 1e-5);
                }
                last = out;
            }
            assert_eq!(last, end);
        }
    }

    #[test]
    fn unbound_stream_cannot_take_an_audible_voices_quota() {
        let config = EngineConfig::new(AudioConfig::default()).with_max_voices(2);
        let mut pool = PreparedBinaural::new(BinauralMode::Parametric, &config, 0, 1, true);
        pool.adaptive = Some(Adaptive::new(1, 2, 60));
        let (control, _) = create_engine(config).unwrap();
        let id = control
            .load_asset_bytes_streaming(
                "pending",
                include_bytes!("../../../testdata/tone_440_1s.wav"),
                Some("wav"),
            )
            .unwrap();
        let mut voices = [Voice::inactive(48000, 0), Voice::inactive(48000, 0)];
        for v in &mut voices {
            v.active = true;
            v.spatial_enabled = true;
        }
        voices[1].priority = 255;
        voices[1].event = Some(Arc::new(RegisteredEvent {
            parameters: vec![],
            definition: Arc::new(
                EventDefinition::new("pending", BusId::MASTER)
                    .with_clip(ClipDefinition::new(control.asset(id).unwrap())),
            ),
            playback_state: None,
        }));
        pool.select(&voices, 480, true);
        assert!(pool.enabled(0, SpatialProfile::Auto));
        assert_eq!(pool.adaptive.as_ref().unwrap().peak_demand, 1);
    }
}
