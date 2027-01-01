use super::{Listener, MotionConfig, SpatialConfig, Vec3, length, spatialize_from, sub};

/// Maximum number of simultaneous views in one stereo mix.
pub const MAX_LISTENERS: usize = 4;

/// Up to six interior `(distance, gain)` knots, with implicit (0, 1) and (1, 0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttenuationCurve {
    knots: [(f32, f32); 6],
}

impl AttenuationCurve {
    /// Rejects unordered or non-interior distances and gains outside `[0, 1]`.
    pub fn new(knots: &[(f32, f32)]) -> Option<Self> {
        let mut result = Self {
            knots: [(1., 0.); 6],
        };
        if knots.len() > result.knots.len() {
            return None;
        }
        let mut previous = 0.;
        for (dst, &(x, gain)) in result.knots.iter_mut().zip(knots) {
            if !(previous < x && x < 1. && (0.0..=1.0).contains(&gain)) {
                return None;
            }
            *dst = (x, gain);
            previous = x;
        }
        Some(result)
    }

    /// Linear interpolation at normalized distance.
    pub fn gain(&self, distance: f32) -> f32 {
        let mut a = (0., 1.);
        for b in self.knots.iter().copied().chain([(1., 0.)]) {
            if distance <= b.0 {
                return a.1 + (b.1 - a.1) * ((distance.max(0.) - a.0) / (b.0 - a.0));
            }
            a = b;
        }
        0.
    }
}

/// One camera with an optional independent player position and player velocity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialListener {
    pub camera: Listener,
    pub attenuation_position: Option<Vec3>,
    /// Metres per second. Supply zero for a teleport.
    pub velocity: Vec3,
    /// Relative power weight in `[0, 1]`. Zero disables this slot.
    pub weight: f32,
}

impl Default for SpatialListener {
    fn default() -> Self {
        Self {
            camera: Listener::default(),
            attenuation_position: None,
            velocity: [0.; 3],
            weight: 1.,
        }
    }
}

impl SpatialListener {
    pub fn is_valid(&self) -> bool {
        (0.0..=1.0).contains(&self.weight)
            && self
                .camera
                .position
                .iter()
                .chain(&self.camera.forward)
                .chain(&self.camera.up)
                .chain(&self.velocity)
                .chain(self.attenuation_position.iter().flatten())
                .all(|x| x.is_finite())
    }
}

/// A single shared source clock and equal-power stereo output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialMix {
    pub gain: f32,
    pub left_gain: f32,
    pub right_gain: f32,
    pub pitch: f32,
}

/// Mix up to four valid listeners by normalized per-channel power. The shared
/// Doppler factor is weighted by audible power (after occlusion and distance).
/// Missing occlusion results mean clear line of sight; `1` means blocked.
pub fn spatialize_listeners(
    listeners: &[SpatialListener],
    position: Vec3,
    velocity: Vec3,
    occlusion: &[f32],
    config: &SpatialConfig,
) -> SpatialMix {
    let transmission: [f32; MAX_LISTENERS] =
        std::array::from_fn(|i| 1. - occlusion.get(i).copied().unwrap_or(0.).clamp(0., 1.));
    spatialize_transmitted(listeners, position, velocity, &transmission, config)
}

/// As for spatialize_listeners, with linear transmission per view. This
/// avoids losing very quiet distant sources to a round trip through 1 - gain.
pub fn spatialize_transmitted(
    listeners: &[SpatialListener],
    position: Vec3,
    velocity: Vec3,
    transmission: &[f32; MAX_LISTENERS],
    config: &SpatialConfig,
) -> SpatialMix {
    spatialize_motion(
        listeners,
        position,
        velocity,
        transmission,
        config,
        MotionConfig::default(),
    )
    .mix
}

/// The dominant slot is the first view with the greatest non-zero audible
/// power. Flags are combined across contributing views for the weighted mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionMix {
    pub mix: SpatialMix,
    pub dominant: Option<u8>,
    pub distance: f32,
    pub flags: u8,
}

/// Version of spatialize_transmitted with an explicit source-clock policy.
pub fn spatialize_motion(
    listeners: &[SpatialListener],
    position: Vec3,
    velocity: Vec3,
    transmission: &[f32; MAX_LISTENERS],
    config: &SpatialConfig,
    motion: MotionConfig,
) -> MotionMix {
    let motion = if motion.is_valid() {
        motion
    } else {
        MotionConfig::default()
    };
    let mut best = (0_f64, None, 0., 1., 0);
    let mut flags = 0;
    let mut weight = 0.;
    let mut power = 0.;
    let mut left = 0.;
    let mut right = 0.;
    let mut pitch = 0.;
    for (i, view) in listeners.iter().take(MAX_LISTENERS).enumerate() {
        if view.weight <= 0. {
            continue;
        }
        let anchor = view.attenuation_position.unwrap_or(view.camera.position);
        let output = spatialize_from(&view.camera, anchor, position, config);
        let transmission = transmission[i].clamp(0., 1.);
        let (factor, guard) = crate::motion::factor(
            sub(position, anchor),
            output.distance,
            view.velocity,
            velocity,
            motion,
        );
        let gain = output.gain * transmission;
        let l = output.left_gain * transmission;
        let r = output.right_gain * transmission;
        if listeners.len() == 1 {
            // Preserve the original one-camera PCM, including pan endpoints.
            return MotionMix {
                mix: SpatialMix {
                    gain,
                    left_gain: l,
                    right_gain: r,
                    pitch: factor,
                },
                dominant: (gain > 0.).then_some(0),
                distance: output.distance,
                flags: guard,
            };
        }
        // Normalize after summation; tiny but valid weights must not lose
        // all their power when multiplied by an attenuated signal.
        let w = f64::from(view.weight);
        let p = w * f64::from(gain).powi(2);
        if p > best.0 {
            best = (p, Some(i as u8), output.distance, factor, guard);
        }
        if p > 0. {
            flags |= guard;
        }
        weight += w;
        power += p;
        left += w * f64::from(l).powi(2);
        right += w * f64::from(r).powi(2);
        pitch += p * f64::from(factor);
    }
    if weight == 0. {
        weight = 1.;
    }
    MotionMix {
        mix: SpatialMix {
            gain: (power / weight).sqrt() as f32,
            left_gain: (left / weight).sqrt() as f32,
            right_gain: (right / weight).sqrt() as f32,
            pitch: if motion.dominant_only {
                best.3
            } else if power > 0. {
                (pitch / power).clamp(0.5, 2.) as f32
            } else {
                1.
            },
        },
        dominant: best.1,
        distance: best.2,
        flags: if motion.dominant_only { best.4 } else { flags },
    }
}

/// Spherical emitter region. Full send inside the inner radius and a smooth
/// fade to silence at the outer radius. All distances are in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReverbZone {
    pub center: Vec3,
    pub inner_radius: f32,
    pub outer_radius: f32,
    pub send: f32,
}

impl ReverbZone {
    pub fn is_valid(&self) -> bool {
        self.center.iter().all(|v| v.is_finite())
            && self.inner_radius >= 0.
            && self.outer_radius.is_finite()
            && self.outer_radius > self.inner_radius
            && (0.0..=1.0).contains(&self.send)
    }

    /// Cubic smoothstep, with zero slope at both boundaries.
    pub fn send_at(&self, position: Vec3) -> f32 {
        let distance = length(sub(position, self.center));
        let x = ((self.outer_radius - distance) / (self.outer_radius - self.inner_radius))
            .clamp(0., 1.);
        self.send * x * x * (3. - 2. * x)
    }
}
