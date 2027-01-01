use super::{BusId, Mixer, MixerError};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Complete, validated post-fader send graph for dense, append-only bus IDs.
/// Compile on the control thread, apply and retire at a render boundary.
pub struct RoutingPlan {
    pub(super) parents: Vec<Option<BusId>>,
    pub(super) sends: Vec<Vec<(BusId, f32, f32)>>,
    keys: Vec<Option<super::Sidechain>>,
    pub(super) order: Vec<usize>,
}

impl RoutingPlan {
    /// `parents[0]` must be `None`; every other bus must have an earlier parent.
    /// Reject duplicate routes, cycles, missing buses and invalid gains.
    pub fn compile(
        parents: Vec<Option<BusId>>,
        routes: impl IntoIterator<Item = (BusId, BusId, f32)>,
        max_sends_per_bus: usize,
    ) -> Result<Self, MixerError> {
        Self::compile_smoothed(
            parents,
            routes.into_iter().map(|(a, b, gain)| (a, b, gain, 5.)),
            max_sends_per_bus,
        )
    }

    /// As in [`Self::compile`], with the duration in ms for updates to each existing edge.
    pub fn compile_smoothed(
        parents: Vec<Option<BusId>>,
        routes: impl IntoIterator<Item = (BusId, BusId, f32, f32)>,
        max_sends_per_bus: usize,
    ) -> Result<Self, MixerError> {
        Self::compile_with_sidechains(parents, routes, max_sends_per_bus, [])
    }
    pub fn compile_with_sidechains(
        parents: Vec<Option<BusId>>,
        routes: impl IntoIterator<Item = (BusId, BusId, f32, f32)>,
        max_sends_per_bus: usize,
        detectors: impl IntoIterator<Item = (BusId, super::Sidechain)>,
    ) -> Result<Self, MixerError> {
        let n = parents.len();
        if parents.first() != Some(&None) {
            return Err(MixerError::MasterBusProtected);
        }
        let mut sends = vec![Vec::new(); n];
        let mut dependents = vec![Vec::new(); n];
        let mut degree = vec![0usize; n];
        for (i, parent) in parents.iter().enumerate().skip(1) {
            let parent = parent.ok_or(MixerError::UnknownParent(BusId(i as u32)))?;
            if parent.raw() as usize >= i {
                return Err(MixerError::UnknownParent(parent));
            }
            dependents[parent.raw() as usize].push(i);
            degree[i] = 1;
        }
        let mut keys = vec![None; n];
        for (target, key) in detectors {
            let source = key.source;
            let i = source.raw() as usize;
            let j = target.raw() as usize;
            if i >= n
                || j >= n
                || i == 0
                || i == j
                || !key.valid()
                || keys[j].replace(key).is_some()
            {
                return Err(MixerError::InvalidSend { source, target });
            }
            dependents[j].push(i);
            degree[i] += 1;
        }
        for (source, target, gain, ms) in routes {
            let i = source.raw() as usize;
            let j = target.raw() as usize;
            if i >= n || j >= n {
                return Err(MixerError::UnknownBus(if i >= n { source } else { target }));
            }
            if i == 0 || i == j || !gain.is_finite() || gain < 0. || !ms.is_finite() || ms < 0. {
                return Err(MixerError::InvalidSend { source, target });
            }
            if sends[i].len() >= max_sends_per_bus {
                return Err(MixerError::TooManySends(source));
            }
            sends[i].push((target, gain.min(16.), ms));
            dependents[j].push(i);
            degree[i] += 1;
        }
        for (i, edges) in sends.iter_mut().enumerate() {
            edges.sort_unstable_by_key(|e| e.0);
            if let Some(pair) = edges.windows(2).find(|pair| pair[0].0 == pair[1].0) {
                return Err(MixerError::InvalidSend {
                    source: BusId(i as u32),
                    target: pair[0].0,
                });
            }
        }
        // Resolve dependencies first; prefer creation order among ready buses.
        let mut ready = BinaryHeap::from([Reverse(0)]);
        let mut order = Vec::with_capacity(n);
        while let Some(Reverse(i)) = ready.pop() {
            order.push(i);
            for &j in &dependents[i] {
                degree[j] -= 1;
                if degree[j] == 0 {
                    ready.push(Reverse(j));
                }
            }
        }
        if order.len() != n {
            // The earliest unresolved bus has its parent resolved, so at
            // least one of its sends still points into the unresolved set.
            let i = degree.iter().position(|&d| d > 0).unwrap();
            let target = dependents
                .iter()
                .enumerate()
                .find(|(j, deps)| degree[*j] > 0 && deps.contains(&i))
                .map(|(j, _)| BusId(j as u32))
                .expect("unresolved dependency");
            return Err(MixerError::InvalidSend {
                source: BusId(i as u32),
                target,
            });
        }
        Ok(Self {
            parents,
            keys,
            sends,
            order,
        })
    }
}

impl Mixer {
    /// Install an entire send graph without sorting or allocating. On a bus
    /// layout or capacity mismatch, leave the existing graph untouched.
    pub fn apply_routing_plan(&mut self, plan: &RoutingPlan) -> bool {
        self.latency.buses.is_empty() && self.install_routes(plan)
    }

    pub(super) fn install_routes(&mut self, plan: &RoutingPlan) -> bool {
        if self.order.len() != plan.order.len()
            || plan.parents.iter().enumerate().any(|(i, &parent)| {
                let slot = &self.buses[i];
                !slot.active
                    || slot.id.raw() as usize != i
                    || slot.parent != parent
                    || plan.sends[i].len() > slot.sends.len()
            })
        {
            return false;
        }
        self.order.copy_from_slice(&plan.order);
        for (bus, &key) in self.buses.iter_mut().zip(&plan.keys) {
            if bus.sidechain.as_ref().map(|e| e.key) != key {
                bus.sidechain =
                    key.map(|k| super::dynamics::Envelope::new(k, self.config.audio.sample_rate));
            }
        }
        for (bus, edges) in self.buses.iter_mut().zip(&plan.sends) {
            // Carry forward ramps by destination, regardless of changes to
            // slot order. Clear only the lookup entries we are about to read.
            for &(target, _, _) in edges {
                self.route_ramps[target.raw() as usize] = None;
            }
            for send in &mut bus.sends {
                if send.active {
                    self.route_ramps[send.target.raw() as usize] = Some(send.gain);
                    send.active = false;
                }
            }
            for (send, &(target, gain, ms)) in bus.sends.iter_mut().zip(edges) {
                send.active = true;
                send.target = target;
                if let Some(ramp) = self.route_ramps[target.raw() as usize] {
                    send.gain = ramp;
                    super::retarget(&mut send.gain, gain, ms);
                } else {
                    send.gain.set_immediate(gain);
                }
            }
        }
        self.invalidate_route_cache();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MixerConfig;
    use std::sync::Arc;

    #[test]
    fn plan_keeps_in_flight_ramps_by_edge_when_send_slots_reorder() {
        let mut mixer = Mixer::new(MixerConfig::default());
        let (master, a, b, c) = (BusId::MASTER, BusId(1), BusId(2), BusId(3));
        for id in [a, b, c] {
            mixer.add_bus(id, Arc::from("bus"), None).unwrap();
        }
        mixer.set_bus_send(a, c, 1.).unwrap();
        mixer.set_bus_send(a, c, 0.).unwrap();
        let mut out = kokoro_types::AudioBuffer::new(2, 120);
        mixer.process(120, &mut out);
        let parents = vec![None, Some(master), Some(master), Some(master)];
        assert!(RoutingPlan::compile(parents.clone(), [(a, b, 1.), (a, b, 1.)], 4).is_err());
        let plan =
            RoutingPlan::compile(parents, [(a, c, 0.), (a, b, 1.), (b, c, 0.25)], 4).unwrap();
        assert!(mixer.apply_routing_plan(&plan));
        assert!((mixer.send_gain(a, c).unwrap() - 0.5).abs() < 1e-5);
        assert_eq!(mixer.send_gain(a, b), Some(1.));
        assert_eq!(mixer.send_gain(b, c), Some(0.25));
        mixer.process(120, &mut out);
        assert_eq!(mixer.send_gain(a, c), Some(0.));
    }

    #[test]
    fn incompatible_plans_preserve_sends_and_cached_estimates() {
        let mut mixer = Mixer::new(MixerConfig {
            max_sends_per_bus: 1,
            ..Default::default()
        });
        let (master, a, b) = (BusId::MASTER, BusId(1), BusId(2));
        mixer.add_bus(a, Arc::from("a"), None).unwrap();
        mixer.add_bus(b, Arc::from("b"), None).unwrap();
        mixer.set_bus_send(a, b, 0.5).unwrap();
        assert_eq!(mixer.estimated_route_gain(a), 1.5);
        for plan in [
            RoutingPlan::compile(vec![None, Some(master)], [], 1).unwrap(),
            RoutingPlan::compile(vec![None, Some(master), Some(a)], [], 1).unwrap(),
            RoutingPlan::compile(
                vec![None, Some(master), Some(master)],
                [(b, a, 1.), (b, master, 1.)],
                2,
            )
            .unwrap(),
        ] {
            assert!(!mixer.apply_routing_plan(&plan));
            assert_eq!(mixer.estimated_route_gain(a), 1.5);
            assert_eq!(mixer.send_gain(a, b), Some(0.5));
        }
        let plan =
            RoutingPlan::compile(vec![None, Some(master), Some(master)], [(b, a, 1.)], 1).unwrap();
        assert!(mixer.apply_routing_plan(&plan));
        assert_eq!(mixer.estimated_route_gain(a), 1.);
        assert_eq!(mixer.estimated_route_gain(b), 2.);
    }
}
