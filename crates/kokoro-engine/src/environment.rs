//! Listener regions feed independent wet buses from one pre-occlusion mono stem.
use crate::spatial::Listeners;
use kokoro_dsp::SmoothedValue;
use kokoro_mixer::Mixer;
use kokoro_types::{AudioBuffer, BusId};

#[derive(Clone, Copy, Debug)]
pub struct EnvironmentZone {
    pub bus: BusId,
    pub center: [f32; 3],
    /// Box half extents in metres. A sphere uses `[radius,0,0]`.
    pub extent: [f32; 3],
    /// Fade distance outside the shape, in metres.
    pub blend: f32,
    pub send: f32,
    pub priority: i32,
}
impl EnvironmentZone {
    pub(crate) fn valid(&self) -> bool {
        let [x, y, z] = self.extent;
        self.center
            .iter()
            .chain(&self.extent)
            .all(|v| v.is_finite())
            && x > 0.
            && ((y > 0. && z > 0.) || (y == 0. && z == 0.))
            && self.blend.is_finite()
            && self.blend > 0.
            && (0.0..=1.).contains(&self.send)
    }
    fn coverage(&self, p: [f32; 3]) -> f32 {
        let d: [f32; 3] = std::array::from_fn(|i| (p[i] - self.center[i]).abs());
        let distance = if self.extent[1] == 0. {
            d.iter().map(|x| x * x).sum::<f32>().sqrt() - self.extent[0]
        } else {
            d.iter()
                .zip(self.extent)
                .map(|(v, r)| (v - r).max(0.).powi(2))
                .sum::<f32>()
                .sqrt()
        };
        (1. - distance / self.blend).clamp(0., 1.)
    }
}

pub(crate) struct Environment {
    zones: Box<[EnvironmentZone]>,
    sends: Vec<(SmoothedValue, f32)>,
    pub active: bool,
    dirty: bool,
    first: bool,
}
impl Environment {
    pub fn new(rate: u32, buses: usize) -> Self {
        Self {
            zones: Box::default(),
            sends: vec![(SmoothedValue::new(0., rate, 65.), 0.); buses],
            active: false,
            dirty: false,
            first: true,
        }
    }
    pub fn replace(&mut self, zones: Box<[EnvironmentZone]>) -> Box<[EnvironmentZone]> {
        self.invalidate();
        std::mem::replace(&mut self.zones, zones)
    }
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }
    pub fn update(&mut self, views: &Listeners) {
        if !std::mem::take(&mut self.dirty) || (self.zones.is_empty() && !self.active) {
            return;
        }
        for (_, v) in &mut self.sends {
            *v = 0.;
        }
        let listeners = &views.views[..views.count];
        let total: f32 = listeners.iter().map(|v| v.weight).sum();
        for view in listeners.iter().filter(|v| v.weight > 0.) {
            let mut remaining = view.weight / total;
            let mut zones = &self.zones[..];
            while let Some(head) = zones.first() {
                let n = zones
                    .iter()
                    .take_while(|z| z.priority == head.priority)
                    .count();
                let mut weights = [0.; crate::MAX_REVERB_ZONES];
                let mut sum = 0.;
                for (i, z) in zones[..n].iter().enumerate() {
                    weights[i] = z.coverage(view.camera.position);
                    sum += weights[i];
                }
                for (i, z) in zones[..n].iter().enumerate() {
                    self.sends[z.bus.0 as usize].1 += z.send * weights[i] * remaining / sum.max(1.);
                }
                remaining *= 1. - sum.min(1.);
                if remaining <= 0. {
                    break;
                }
                zones = &zones[n..];
            }
        }
        self.active = false;
        for (ramp, v) in &mut self.sends {
            if self.first {
                ramp.set_immediate(*v);
            } else {
                ramp.set_target(*v);
            }
            self.active |= ramp.upper_bound_after(0) > 0.;
        }
        self.first = false;
    }
    pub fn fading_out(&self) -> bool {
        self.active && self.sends.iter().all(|(r, _)| r.target() == 0.)
    }
    pub fn route(&self, m: &Mixer, after: usize) -> f32 {
        if !self.active {
            return 0.;
        }
        self.sends
            .iter()
            .enumerate()
            .filter_map(|(i, (r, _))| {
                let w = r.upper_bound_after(after);
                (w > 0.).then(|| w * m.estimated_route_gain_after(BusId(i as u32), after))
            })
            .sum()
    }
    pub fn distribute(&mut self, mono: &[f32], scratch: &mut AudioBuffer, mixer: &mut Mixer) {
        self.active = false;
        for (i, (r, _)) in self.sends.iter_mut().enumerate() {
            if r.upper_bound_after(0) == 0. {
                continue;
            }
            for (j, &v) in mono.iter().enumerate() {
                let x = v * r.next();
                for c in 0..scratch.channels() as usize {
                    *scratch.sample_mut(c, j) = x;
                }
            }
            mixer.add_to_bus(BusId(i as u32), scratch, mono.len());
            self.active |= r.upper_bound_after(0) > 0.;
        }
    }
}
