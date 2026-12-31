//! Fixed-memory direct FIR, shared by the synthetic and measured models.
use crate::{EngineConfig, spatial::Direction, voice::Voice};
use kokoro_dsp::SmoothedValue;
use kokoro_spatial::{BinauralMode, MAX_HRIR_TAPS, MAX_LISTENERS};
use kokoro_types::VoiceHandle;

/// Default maximum of real slots times stereo FIR tap pairs per frame.
pub const DEFAULT_BINAURAL_TAP_BUDGET: usize = 32_768;

type Kernel = [[f32; 2]; MAX_HRIR_TAPS];
type Directions = [Direction; MAX_LISTENERS];

/// The pool belongs to physical slots, not logical or scheduled voices.
/// It is allocated and charged before publication and retired as one item.
pub(crate) struct PreparedBinaural {
    mode: BinauralMode,
    limit: usize,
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

    pub fn new(mode: BinauralMode, config: &EngineConfig, bytes: usize, limit: usize) -> Self {
        let rate = config.audio.sample_rate;
        let slots = (0..config.max_voices)
            .map(|_| Convolver::new(rate))
            .collect();
        Self {
            mode,
            limit,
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

    // One bounded histogram per block. No sorting, clock or heap in the callback.
    pub fn select(&mut self, voices: &[Voice]) {
        if self.disabling || self.limit >= self.slots.len() {
            return;
        }
        let eligible = |v: &Voice| v.active && !v.paused && v.spatial_enabled && !v.is_draining();
        let mut counts = [0usize; 256];
        for v in voices.iter().filter(|v| eligible(v)) {
            counts[v.priority as usize] += 1;
        }
        let mut remaining = self.limit;
        for n in counts.iter_mut().rev() {
            *n = (*n).min(remaining);
            remaining -= *n;
        }
        for (slot, v) in self.slots.iter_mut().zip(voices) {
            if eligible(v) {
                let quota = &mut counts[v.priority as usize];
                slot.overflow = *quota == 0;
                *quota = quota.saturating_sub(1);
            }
        }
    }

    pub fn enabled(&self, index: usize) -> bool {
        !self.disabling && !self.slots[index].overflow
    }

    pub fn prepare(
        &mut self,
        index: usize,
        voice: &Voice,
        paths: Directions,
        reset: bool,
        first: bool,
    ) -> Option<&mut Convolver> {
        let bypass = !self.enabled(index);
        let slot = &mut self.slots[index];
        if !voice.spatial_enabled {
            return None;
        }
        let new_owner = slot.owner != voice.handle || reset;
        if new_owner {
            if bypass || voice.is_draining() {
                slot.owner = VoiceHandle(0);
                return None;
            }
            slot.owner = voice.handle;
            slot.history.fill(0.);
            slot.cursor = 0;
            slot.paths = None;
            slot.blend
                .set_immediate(if first || reset { 1. } else { 0. });
        }
        if bypass {
            slot.blend.set_target(0.);
            if slot.blend.current() == 0. {
                return None;
            }
        } else if !voice.is_draining() {
            slot.blend.set_target(1.);
            if slot.paths != Some(paths) {
                slot.paths = Some(paths);
                let mut impulse = [[0.; 2]; MAX_HRIR_TAPS];
                let mut len = 0;
                for path in paths {
                    if path.weight > 0. {
                        len = len.max(self.mode.add_response(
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

pub(crate) struct Convolver {
    owner: VoiceHandle,
    overflow: bool,
    paths: Option<Directions>,
    history: [f32; MAX_HRIR_TAPS],
    cursor: usize,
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
            owner: VoiceHandle(0),
            overflow: false,
            paths: None,
            history: [0.; MAX_HRIR_TAPS],
            cursor: 0,
            current: [[0.; 2]; MAX_HRIR_TAPS],
            target: [[0.; 2]; MAX_HRIR_TAPS],
            len: 0,
            target_len: 0,
            remaining: 0,
            blend: SmoothedValue::new(0., rate, 5.),
        }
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

    pub fn sample(&mut self, input: f32, dry: [f32; 2]) -> [f32; 2] {
        let blend = self.blend.next();
        if blend == 0. {
            // A paused sibling can keep a disabled pool alive. Never reuse
            // this old delay line if the host enables it again meanwhile.
            self.owner = VoiceHandle(0);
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
        self.cursor = (self.cursor + MAX_HRIR_TAPS - 1) % MAX_HRIR_TAPS;
        self.history[self.cursor] = input;
        // Accumulate independent lanes to avoid a single dependency chain.
        // Split at the circular wrap so the inner loop reads contiguous data.
        let mut lanes = [[0.; 2]; 4];
        let first = self.len.min(MAX_HRIR_TAPS - self.cursor);
        let (a, b) = self.current[..self.len].split_at(first);
        for (coeff, samples) in [(a, &self.history[self.cursor..]), (b, &self.history[..])] {
            let (blocks, rest) = coeff.as_chunks::<4>();
            for (block, x) in blocks.iter().zip(samples.as_chunks::<4>().0) {
                for i in 0..4 {
                    for ear in 0..2 {
                        lanes[i][ear] += x[i] * block[i][ear];
                    }
                }
            }
            for (tap, x) in rest.iter().zip(&samples[blocks.len() * 4..]) {
                for ear in 0..2 {
                    lanes[0][ear] += x * tap[ear];
                }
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
    poles: [SmoothedValue; 2],
    last: [f32; 2],
}

impl OcclusionFilter {
    pub fn new(rate: u32) -> Self {
        Self {
            poles: [SmoothedValue::new(0., rate, 5.); 2],
            last: [0.; 2],
        }
    }

    pub fn prepare(&mut self, poles: [f32; 2], reset: bool) {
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

    pub fn sample(&mut self, input: [f32; 2]) -> [f32; 2] {
        for (ch, x) in input.into_iter().enumerate() {
            let pole = self.poles[ch].next();
            self.last[ch] = if pole == 0. {
                x
            } else {
                (1. - pole) * x + pole * self.last[ch]
            };
        }
        self.last
    }

    pub fn tail_frames(&self) -> usize {
        let pole = self.poles[0]
            .upper_bound_after(0)
            .max(self.poles[1].upper_bound_after(0));
        if pole == 0. {
            0
        } else {
            (1e-5f32.ln() / pole.ln()).ceil() as usize
        }
    }
}
