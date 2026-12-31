//! Spatial audio math for Kokoro.
//!
//! Distance attenuation, stereo panning, Doppler pitch and binaural responses.
//! Prepare [`HrirBank`] on a host thread; directional lookups and response
//! synthesis allocate nothing. No engine or game-engine dependency.

#![forbid(unsafe_code)]

use std::f32::consts::FRAC_PI_4;

mod binaural;
mod scene;
pub use binaural::{BinauralMode, HrirBank, HrirDirection, MAX_HRIR_DIRECTIONS, MAX_HRIR_TAPS};
pub use scene::{
    AttenuationCurve, MAX_LISTENERS, ReverbZone, SpatialListener, SpatialMix, spatialize_listeners,
    spatialize_transmitted,
};

/// A 3D vector represented as a plain array, compatible with Godot and most
/// game engines without extra conversion.
pub type Vec3 = [f32; 3];

/// The listener pose used as the reference frame for spatialization.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listener {
    /// World-space position.
    pub position: Vec3,
    /// Normalized-ish forward direction. Defaults to `-Z` (Godot convention).
    pub forward: Vec3,
    /// Normalized-ish up direction. Defaults to `+Y`.
    pub up: Vec3,
}

impl Default for Listener {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0],
            forward: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
        }
    }
}

impl Listener {
    /// Unit vector in camera space (+X right, +Y up, −Z front). A coincident
    /// source uses the front response. The independent distance anchor does
    /// not affect head orientation.
    pub fn local_direction(&self, position: Vec3) -> Vec3 {
        let front = [0., 0., -1.];
        let Some(direction) = normalize(sub(position, self.position)) else {
            return front;
        };
        let right = self.right();
        let forward = self.forward_normalized();
        normalize([
            dot(direction, right),
            dot(direction, cross(right, forward)),
            -dot(direction, forward),
        ])
        .unwrap_or(front)
    }

    /// Creates a listener at `position` facing `-Z`.
    pub fn at(position: Vec3) -> Self {
        Self {
            position,
            ..Self::default()
        }
    }

    /// Returns the normalized forward vector.
    pub fn forward_normalized(&self) -> Vec3 {
        normalize(self.forward).unwrap_or([0.0, 0.0, -1.0])
    }

    /// Returns the normalized right vector (`forward × up`).
    pub fn right(&self) -> Vec3 {
        let forward = self.forward_normalized();
        let up = normalize(self.up).unwrap_or([0.0, 1.0, 0.0]);
        let right = cross(forward, up);
        normalize(right).unwrap_or([1.0, 0.0, 0.0])
    }
}

/// Distance attenuation model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttenuationModel {
    /// No distance attenuation.
    None,
    /// Linear roll-off between `min_distance` and `max_distance`.
    Linear,
    /// Piecewise-linear gain over normalized distance between min and max.
    Curve(AttenuationCurve),
    /// Inverse distance roll-off: `min / (min + rolloff * (d - min))`.
    InverseDistance {
        /// Controls how quickly the volume drops with distance.
        rolloff: f32,
    },
    /// Exponential roll-off: `(min / d)^rolloff`.
    Exponential {
        /// Controls how quickly the volume drops with distance.
        rolloff: f32,
    },
}

/// Spatialization parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialConfig {
    /// Distance at which attenuation starts. Defaults to `1.0`.
    pub min_distance: f32,
    /// Distance beyond which a source is silent. Defaults to `100.0`.
    pub max_distance: f32,
    /// Distance attenuation model.
    pub attenuation: AttenuationModel,
    /// Multiplier applied to the final gain. Defaults to `1.0`.
    pub gain: f32,
}

impl Default for SpatialConfig {
    fn default() -> Self {
        Self {
            min_distance: 1.0,
            max_distance: 100.0,
            attenuation: AttenuationModel::InverseDistance { rolloff: 1.0 },
            gain: 1.0,
        }
    }
}

/// Result of spatializing one source relative to a listener.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialOutput {
    /// Distance between listener and emitter.
    pub distance: f32,
    /// Pan position in `[-1, 1]` (`-1` left, `1` right).
    pub pan: f32,
    /// Final distance-attenuated gain (before panning).
    pub gain: f32,
    /// Gain applied to the left output channel.
    pub left_gain: f32,
    /// Gain applied to the right output channel.
    pub right_gain: f32,
    /// Whether the source is behind the listener (`forward · direction < 0`).
    pub behind: bool,
}

/// Computes spatialization gains for an emitter at `emitter_position`.
pub fn spatialize(
    listener: &Listener,
    emitter_position: Vec3,
    config: &SpatialConfig,
) -> SpatialOutput {
    spatialize_from(listener, listener.position, emitter_position, config)
}

/// Panning and behind use the camera; distance gain uses the player/ear anchor.
pub fn spatialize_from(
    listener: &Listener,
    attenuation_position: Vec3,
    emitter_position: Vec3,
    config: &SpatialConfig,
) -> SpatialOutput {
    let delta = sub(emitter_position, listener.position);
    let camera_distance = length(delta);
    let distance = length(sub(emitter_position, attenuation_position));
    let gain = distance_gain(distance, config);

    let pan = if camera_distance > 1e-6 && camera_distance.is_finite() {
        let direction = scale(delta, 1.0 / camera_distance);
        let right = listener.right();
        dot(direction, right).clamp(-1.0, 1.0)
    } else {
        0.0
    };

    let behind = if camera_distance > 1e-6 {
        dot(
            scale(delta, 1.0 / camera_distance),
            listener.forward_normalized(),
        ) < 0.0
    } else {
        false
    };

    let (left, right) = constant_power_pan(pan);
    SpatialOutput {
        distance,
        pan,
        gain,
        left_gain: left * gain,
        right_gain: right * gain,
        behind,
    }
}

/// Converts a pan position in `[-1, 1]` into constant-power stereo gains.
pub fn constant_power_pan(pan: f32) -> (f32, f32) {
    let pan = pan.clamp(-1.0, 1.0);
    let angle = (pan + 1.0) * FRAC_PI_4;
    (angle.cos(), angle.sin())
}

/// Computes distance attenuation gain for `distance`.
pub fn distance_gain(distance: f32, config: &SpatialConfig) -> f32 {
    let min = config.min_distance.max(0.0);
    let max = config.max_distance.max(min);
    let distance = distance.max(0.0);

    let base = if distance <= min {
        1.0
    } else {
        if max > min && distance >= max {
            return 0.0;
        }
        match config.attenuation {
            AttenuationModel::None => 1.0,
            AttenuationModel::Curve(curve) => {
                if max <= min {
                    return 0.0;
                }
                curve.gain((distance - min) / (max - min))
            }
            AttenuationModel::Linear => {
                if max > min {
                    let t = (distance - min) / (max - min);
                    (1.0 - t).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
            AttenuationModel::InverseDistance { rolloff } => {
                let rolloff = rolloff.max(0.0);
                let denom = min.max(1e-4) + rolloff * (distance - min);
                if denom <= 0.0 {
                    0.0
                } else {
                    (min.max(1e-4) / denom).clamp(0.0, 1.0)
                }
            }
            AttenuationModel::Exponential { rolloff } => {
                let rolloff = rolloff.max(0.0);
                let ratio = min.max(1e-4) / distance.max(1e-4);
                ratio.powf(rolloff).clamp(0.0, 1.0)
            }
        }
    };
    (base * config.gain).clamp(0.0, 16.0)
}

/// Computes a Doppler pitch factor given listener/emitter positions and
/// velocities.
///
/// A source moving toward the listener yields a factor above `1.0`. The result
/// is clamped to `[0.5, 2.0]` to keep resampling stable.
pub fn doppler_pitch(
    listener_position: Vec3,
    listener_velocity: Vec3,
    emitter_position: Vec3,
    emitter_velocity: Vec3,
    speed_of_sound: f32,
) -> f32 {
    let speed = speed_of_sound.max(1.0);
    let delta = sub(emitter_position, listener_position);
    let Some(direction) = normalize(delta) else {
        return 1.0;
    };
    let relative_velocity = dot(sub(emitter_velocity, listener_velocity), direction);
    if !relative_velocity.is_finite() {
        return 1.0;
    }
    (speed / (speed + relative_velocity).max(1.0)).clamp(0.5, 2.0)
}

/// Computes a simple 2D pan position from an emitter offset on the X axis.
pub fn pan_2d(offset_x: f32, listener_range: f32) -> f32 {
    if listener_range <= 0.0 {
        return 0.0;
    }
    (offset_x / listener_range).clamp(-1.0, 1.0)
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(v: Vec3, s: f32) -> Vec3 {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn length(v: Vec3) -> f32 {
    dot(v, v).sqrt()
}

fn normalize(v: Vec3) -> Option<Vec3> {
    let len = length(v);
    if len <= 1e-6 || !len.is_finite() {
        None
    } else {
        Some(scale(v, 1.0 / len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_right_is_plus_x_when_facing_minus_z() {
        let listener = Listener::default();
        assert_eq!(listener.right(), [1.0, 0.0, 0.0]);
    }

    #[test]
    fn source_on_right_pans_right() {
        let listener = Listener::default();
        let config = SpatialConfig {
            min_distance: 100.0,
            max_distance: 200.0,
            attenuation: AttenuationModel::None,
            gain: 1.0,
        };
        let out = spatialize(&listener, [10.0, 0.0, 0.0], &config);
        assert!(out.pan > 0.99);
        assert!(out.right_gain > out.left_gain);
        assert!(!out.behind);
    }

    #[test]
    fn source_behind_is_detected() {
        let listener = Listener::default();
        let config = SpatialConfig {
            min_distance: 100.0,
            ..SpatialConfig::default()
        };
        let out = spatialize(&listener, [0.0, 0.0, 10.0], &config);
        assert!(out.behind);
        assert!((out.pan).abs() < 1e-4);
    }

    #[test]
    fn attenuation_models_drop_with_distance() {
        let config = SpatialConfig {
            min_distance: 1.0,
            max_distance: 100.0,
            attenuation: AttenuationModel::InverseDistance { rolloff: 1.0 },
            gain: 1.0,
        };
        let near = distance_gain(1.0, &config);
        let far = distance_gain(10.0, &config);
        assert!((near - 1.0).abs() < 1e-5);
        assert!(far < near);
        assert_eq!(distance_gain(100.0, &config), 0.0);

        let linear = SpatialConfig {
            attenuation: AttenuationModel::Linear,
            ..config
        };
        assert!((distance_gain(50.5, &linear) - 0.5).abs() < 0.01);
    }

    #[test]
    fn doppler_approaching_source_raises_pitch() {
        let pitch = doppler_pitch(
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [-10.0, 0.0, 0.0],
            343.0,
        );
        assert!(pitch > 1.0);
    }
}
