//! Shared source-clock policy for a moving source heard by one or more views.
use crate::{Vec3, dot, length, sub};

/// World-space metres and seconds. The engine rejects invalid settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionConfig {
    /// 1..=20,000 metres/second.
    pub speed_of_sound: f32,
    /// 0..=100 metres around the distance anchor. Zero disables softening.
    pub near_radius: f32,
    /// Use the loudest view's pitch instead of a power-weighted mean.
    pub dominant_only: bool,
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            speed_of_sound: 343.,
            near_radius: 0.5,
            dominant_only: false,
        }
    }
}

impl MotionConfig {
    pub fn is_valid(self) -> bool {
        (1.0..=20_000.).contains(&self.speed_of_sound) && (0.0..=100.).contains(&self.near_radius)
    }
}

/// Why a Doppler factor was softened, limited or discarded. Flags can combine.
pub const MOTION_NEAR: u8 = 1;
pub const MOTION_CLIPPED: u8 = 2;
pub const MOTION_OUTLIER: u8 = 4;

pub(crate) fn factor(
    delta: Vec3,
    distance: f32,
    listener_velocity: Vec3,
    source_velocity: Vec3,
    config: MotionConfig,
) -> (f32, u8) {
    if distance <= 1e-6 {
        return (1., MOTION_NEAR);
    }
    if !distance.is_finite() {
        return (1., MOTION_OUTLIER);
    }
    if listener_velocity == source_velocity {
        return (1., 0);
    }
    let c = config.speed_of_sound;
    // Do not let teleport-derived or overflowing velocities pin pitch at an endpoint.
    let limit_squared = (4. * c).powi(2);
    if [listener_velocity, source_velocity].iter().any(|&v| {
        let squared = dot(v, v);
        !squared.is_finite() || squared > limit_squared
    }) {
        return (1., MOTION_OUTLIER);
    }
    let dir = delta.map(|v| v / distance);
    // Positive listener radial speed approaches the source. Positive source
    // radial speed recedes from the listener. Keep both factors subsonic.
    let observer = dot(listener_velocity, dir);
    let source = dot(source_velocity, dir);
    let floor = c * 0.01;
    let ratio = (c + observer).max(floor) / (c + source).max(floor);
    let mut flags = if !(0.5..=2.).contains(&ratio) || c + observer < floor || c + source < floor {
        MOTION_CLIPPED
    } else {
        0
    };
    let mut pitch = ratio.clamp(0.5, 2.);
    if distance < config.near_radius {
        let t = distance / config.near_radius;
        pitch = 1. + (pitch - 1.) * t * t * (3. - 2. * t);
        flags |= MOTION_NEAR;
    }
    (pitch, flags)
}

/// Doppler ratio for two independently moving objects in a stationary medium.
/// A coincident pair, invalid setting, or velocity above four times the speed
/// of sound yields unity. Position changes alone never imply a velocity.
pub fn doppler_pitch(
    listener_position: Vec3,
    listener_velocity: Vec3,
    emitter_position: Vec3,
    emitter_velocity: Vec3,
    speed_of_sound: f32,
) -> f32 {
    let config = MotionConfig {
        speed_of_sound,
        ..Default::default()
    };
    if !config.is_valid() {
        return 1.;
    }
    let delta = sub(emitter_position, listener_position);
    factor(
        delta,
        length(delta),
        listener_velocity,
        emitter_velocity,
        config,
    )
    .0
}
