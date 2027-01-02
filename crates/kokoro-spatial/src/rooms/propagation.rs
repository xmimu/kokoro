//! Control-side combination of direct ray hits and diffracted portal paths.
use super::{MAX_PORTALS, Portal, Route, Vec3, valid};

pub const MAX_RAYS: usize = 32;
pub const MAX_LAYERS: usize = 4;
// Bound the number of path evaluations even if many doors move together.
const MAX_SPLITS: usize = 4;

/// A panel covers the entire frame at zero displacement. The host supplies
/// the world-space displacement from closed along either in-plane axis.
#[derive(Clone, Copy, Debug, Default)]
pub struct SlidingPanel {
    pub portal_index: usize,
    pub offset: Vec3,
    /// Low, mid and high linear pressure transmission through the panel.
    pub transmission: Vec3,
}

/// One target for one emitter/listener pair. Distance and air loss are separate.
#[derive(Clone, Copy, Debug)]
pub struct AcousticSolution {
    pub hits: usize,
    pub blocked: f32,
    /// Mean pressure on obstructed rays. Submit with `blocked` to the engine.
    pub transmission: Vec3,
    /// Pressure including unobstructed rays, useful for diagnostics.
    pub gain: Vec3,
    /// Optional virtual position for stationary emitters. Keep real motion
    /// for Doppler sources.
    pub apparent: Vec3,
    pub excess_seconds: f32,
}

fn material(bands: Vec3) -> bool {
    bands.into_iter().all(|x| (0.0..=1.).contains(&x))
}

#[derive(Clone, Copy)]
struct Split {
    gap: Portal,
    covered: Portal,
    material: Vec3,
    fraction: f32,
}

impl SlidingPanel {
    fn split(self, frame: Portal) -> Option<Split> {
        if !material(self.transmission) || !valid(self.offset) {
            return None;
        }
        let mut gap = frame;
        let mut covered = frame;
        let mut fraction = 0.;
        if let Some(axis) = self.offset.iter().position(|&x| x != 0.) {
            let half = frame.extent[axis];
            if half == 0. || self.offset[axis + 1..].iter().any(|&x| x != 0.) {
                return None;
            }
            let dx = self.offset[axis];
            fraction = (dx.abs() / (2. * half)).min(1.);
            if fraction > 0. && fraction < 1. {
                gap.center[axis] -= dx.signum() * half * (1. - fraction);
                covered.center[axis] += dx.signum() * half * fraction;
                gap.extent[axis] *= fraction;
                covered.extent[axis] *= 1. - fraction;
                if !gap.valid() || !covered.valid() {
                    return None;
                }
            }
        }
        gap.open *= fraction;
        covered.open *= 1. - fraction;
        Some(Split {
            gap,
            covered,
            material: self.transmission,
            fraction,
        })
    }
}

#[derive(Default)]
struct Arrival {
    bands: Vec3,
    offset: Vec3,
    excess: f32,
}

impl Arrival {
    fn solve(
        frames: &[Portal],
        panels: &[SlidingPanel],
        a: u32,
        ear: Vec3,
        b: u32,
        source: Vec3,
    ) -> Option<Self> {
        if frames.len() > MAX_PORTALS
            || panels.len() > frames.len()
            || !valid(ear)
            || !valid(source)
            || !frames.iter().all(|p| p.valid())
        {
            return None;
        }
        let mut splits = [None; MAX_PORTALS];
        for panel in panels {
            let split = panel.split(*frames.get(panel.portal_index)?)?;
            if splits[panel.portal_index].replace(split).is_some() {
                return None;
            }
        }
        // No doorway bypasses a same-room obstacle. A disconnected graph
        // still permits transmission along the host's measured rays.
        if a == b || frames.is_empty() {
            return Some(Self::default());
        }
        let mut plan = [frames[0]; MAX_PORTALS];
        let plan = &mut plan[..frames.len()];
        plan.copy_from_slice(frames);
        // Choose the room sequence once. Charge the union of the gap and
        // panel, so a door off the chosen route cannot duplicate the signal.
        for (p, split) in plan.iter_mut().zip(splits) {
            if let Some(s) = split {
                let t = s.material.into_iter().fold(0., f32::max);
                p.open = s.gap.open + s.covered.open * t * t;
            }
        }
        let Some(route) = Route::find(plan, a, ear, b, source) else {
            return Some(Self::default());
        };
        plan.copy_from_slice(frames);
        let mut moving = [0; MAX_SPLITS];
        let mut count = 0;
        let mut panel_count = 0;
        let mut fixed = [1.; 3];
        for &i in &route.ids[..route.len] {
            let Some(s) = splits[i] else { continue };
            panel_count += 1;
            if s.fraction == 1. {
                continue;
            }
            // Reserve detailed geometry by position along the route. Opening
            // one panel must not change the model used for another.
            if s.fraction > 0. && panel_count <= MAX_SPLITS {
                moving[count] = i;
                count += 1;
            } else {
                // Closed panels are exact. Any further partially covered
                // frames use their area-weighted power across the full frame.
                for (g, t) in fixed.iter_mut().zip(s.material) {
                    *g *= (s.fraction + (1. - s.fraction) * t * t).sqrt();
                }
            }
        }
        let mut power = [0.; 3];
        let mut offset = [0.; 3];
        let mut excess = 0.;
        for mask in 0..1usize << count {
            let mut pressure = fixed;
            for (bit, &i) in moving[..count].iter().enumerate() {
                let s = splits[i]?;
                plan[i] = if mask & (1 << bit) == 0 {
                    s.gap
                } else {
                    for (g, t) in pressure.iter_mut().zip(s.material) {
                        *g *= t;
                    }
                    s.covered
                };
            }
            let path = route.trace(plan, ear, source);
            for k in 0..3 {
                pressure[k] *= path.bands[k];
                power[k] += pressure[k] * pressure[k];
            }
            // Track the mid-band energy centroid, including when a sliver
            // opens or closes. Never switch between two virtual emitters.
            let weight = pressure[1] * pressure[1];
            for k in 0..3 {
                offset[k] += (path.apparent[k] - source[k]) * weight;
            }
            excess += path.excess_seconds * weight;
        }
        if power[1] > 0. {
            offset = offset.map(|x| x / power[1]);
            excess /= power[1];
        }
        Some(Self {
            bands: power.map(|p| p.min(1.).sqrt()),
            offset,
            excess,
        })
    }
}

impl AcousticSolution {
    /// Combine up to 32 equally weighted physical rays. An empty inner
    /// slice is a clear ray. Supply a material once per distinct barrier.
    /// Disconnected rooms use direct rays alone. Malformed inputs return None.
    /// The first four sliding doors along the route use split geometry.
    /// Further doors retain the same material and area weighting over their
    /// full frames. No allocation or host callbacks.
    pub fn solve(
        portals: &[Portal],
        panels: &[SlidingPanel],
        rays: &[&[Vec3]],
        ear_room: u32,
        ear: Vec3,
        source_room: u32,
        source: Vec3,
    ) -> Option<Self> {
        if rays.is_empty() || rays.len() > MAX_RAYS {
            return None;
        }
        let path = Arrival::solve(portals, panels, ear_room, ear, source_room, source)?;
        let mut hits = 0;
        let mut transmission = [0.; 3];
        for &ray in rays {
            if ray.is_empty() {
                continue;
            }
            if ray.len() > MAX_LAYERS {
                return None;
            }
            let mut direct = [1.; 3];
            for &layer in ray {
                if !material(layer) {
                    return None;
                }
                for (g, t) in direct.iter_mut().zip(layer) {
                    *g *= t;
                }
            }
            for k in 0..3 {
                transmission[k] += direct[k].max(path.bands[k]);
            }
            hits += 1;
        }
        let blocked = hits as f32 / rays.len() as f32;
        transmission = transmission.map(|v| v / hits.max(1) as f32);
        let gain = transmission.map(|t| 1. - blocked * (1. - t));
        let steer = blocked * path.bands[1].powf(0.25);
        Some(Self {
            hits,
            blocked,
            transmission,
            gain,
            apparent: std::array::from_fn(|i| source[i] + steer * path.offset[i]),
            excess_seconds: path.excess,
        })
    }
}
