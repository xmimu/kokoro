//! Compensation belongs to the receiving mix graph, never to a voice clock.
//! All graph walks, sizes, and allocations are resolved before publication.
use super::{BusId, Mixer, RoutingPlan};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Hard limit on a group's declared path latency, in sample frames.
pub const MAX_GROUP_LATENCY: usize = 65_536;
const MAX_PLAN_FRAMES: usize = 1 << 20;
const MAX_RESIDENT_FRAMES: usize = 4 * MAX_PLAN_FRAMES;

/// Shared by the engine's pending, active and retired compensation plans.
#[derive(Default)]
pub struct LatencyBudget(Arc<AtomicUsize>);

struct Charge(Arc<AtomicUsize>, usize);
impl Drop for Charge {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct DelayLine {
    samples: Vec<[f32; 2]>,
    position: usize,
    priming: bool,
}

impl DelayLine {
    fn new(length: usize, charge: &mut Charge) -> Option<Self> {
        if length == 0 {
            return Some(Self::default());
        }
        let total = charge.1.checked_add(length)?;
        if total > MAX_PLAN_FRAMES {
            return None;
        }
        // Charge before allocation, including staging. Partial failures drop
        // the charge on this control thread along with all prepared lines.
        // 1.94 lacks try_update; fetch_update is deprecated in 1.101.
        let mut used = charge.0.load(Ordering::Relaxed);
        loop {
            let next = used
                .checked_add(length)
                .filter(|&n| n <= MAX_RESIDENT_FRAMES)?;
            match charge
                .0
                .compare_exchange_weak(used, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(current) => used = current,
            }
        }
        charge.1 = total;
        Some(Self {
            samples: vec![[0.; 2]; length],
            position: 0,
            priming: false,
        })
    }

    pub(super) fn active(&self) -> bool {
        !self.samples.is_empty()
    }

    fn preserve(&mut self, previous: &mut Self) {
        if self.samples.len() == previous.samples.len() {
            std::mem::swap(self, previous);
        }
    }

    /// Invalidate buffered samples in constant time. The next pass replaces
    /// all of them before any previously buffered frame can be heard.
    pub(super) fn discard(&mut self) {
        self.position = 0;
        self.priming = true;
    }

    pub(super) fn tick(&mut self, channel: usize, input: f32) -> f32 {
        let old = std::mem::replace(&mut self.samples[self.position][channel], input);
        if self.priming { 0. } else { old }
    }

    pub(super) fn advance(&mut self) {
        self.position += 1;
        if self.position == self.samples.len() {
            self.position = 0;
            self.priming = false;
        }
    }

    pub(super) fn process(&mut self, buffer: &mut kokoro_types::AudioBuffer, frames: usize) {
        for i in 0..frames {
            for ch in 0..buffer.channels() as usize {
                let sample = buffer.sample_mut(ch, i);
                *sample = self.tick(ch, *sample);
            }
            self.advance();
        }
    }
}

#[derive(Default)]
pub(super) struct BusDelays {
    pub direct: DelayLine,
    pub parent: DelayLine,
    pub sends: Vec<(BusId, DelayLine)>,
    pub bypass: Vec<DelayLine>,
}

#[derive(Default)]
pub(super) struct LatencyPlan {
    pub buses: Vec<BusDelays>,
    _charge: Option<Charge>,
}

impl LatencyPlan {
    pub fn send_line(&mut self, bus: usize, slot: usize, target: BusId) -> Option<&mut DelayLine> {
        let sends = &mut self.buses.get_mut(bus)?.sends;
        // Prepared routes use sorted slots. Incremental edits can reuse a
        // different slot, but the delay still belongs to the same destination.
        let index = if sends.get(slot).is_some_and(|s| s.0 == target) {
            slot
        } else {
            sends.binary_search_by_key(&target, |s| s.0).ok()?
        };
        let line = &mut sends[index].1;
        line.active().then_some(line)
    }
}

/// Single-use route transaction. Return the consumed transaction to a control
/// thread for destruction; it owns the previous graph's delay storage.
pub struct PreparedRouting {
    routes: RoutingPlan,
    latency: LatencyPlan,
    consumed: bool,
}

impl RoutingPlan {
    /// Prepare all paths feeding the selected groups. `groups` contains
    /// (bus, maximum accumulated frames); `effects` is indexed by dense bus ID
    /// and insertion index. An empty group list disables all compensation.
    /// Returns `None` on invalid layout or insufficient frame budget.
    pub fn prepare_latency(
        self,
        groups: &[(BusId, usize)],
        effects: &[Vec<usize>],
        budget: &LatencyBudget,
    ) -> Option<PreparedRouting> {
        if groups.is_empty() {
            return Some(PreparedRouting {
                routes: self,
                latency: LatencyPlan::default(),
                consumed: false,
            });
        }
        let count = self.parents.len();
        if effects.len() != count {
            return None;
        }
        let mut selected = vec![false; count];
        for &(id, limit) in groups {
            if !(1..=MAX_GROUP_LATENCY).contains(&limit) {
                return None;
            }
            *selected.get_mut(id.raw() as usize)? = true;
        }
        let targets = |i: usize| {
            self.parents[i]
                .into_iter()
                .chain(self.sends[i].iter().map(|s| s.0))
                .map(|id| id.raw() as usize)
        };
        // A source reaching multiple selected groups needs just one aligned
        // internal mix. Extra delay on its outgoing edges is destination-local.
        for &i in &self.order {
            selected[i] = selected[i] || targets(i).any(|j| selected[j]);
        }
        let mut input = vec![0usize; count];
        let mut output = vec![0usize; count];
        for &i in self.order.iter().rev() {
            if !selected[i] {
                continue;
            }
            output[i] = effects[i]
                .iter()
                .copied()
                .try_fold(input[i], usize::checked_add)?;
            for j in targets(i).filter(|&j| selected[j]) {
                input[j] = input[j].max(output[i]);
            }
        }
        if groups
            .iter()
            .any(|&(id, limit)| output[id.raw() as usize] > limit)
        {
            return None;
        }
        let mut charge = Charge(budget.0.clone(), 0);
        let mut buses = Vec::with_capacity(count);
        for i in 0..count {
            let mut bus = BusDelays::default();
            if selected[i] {
                bus.direct = DelayLine::new(input[i], &mut charge)?;
                let gap = |id: BusId| input[id.raw() as usize].saturating_sub(output[i]);
                if let Some(parent) = self.parents[i] {
                    bus.parent = DelayLine::new(gap(parent), &mut charge)?;
                }
                for &(target, _, _) in &self.sends[i] {
                    bus.sends
                        .push((target, DelayLine::new(gap(target), &mut charge)?));
                }
                for &latency in &effects[i] {
                    bus.bypass.push(DelayLine::new(latency, &mut charge)?);
                }
            }
            buses.push(bus);
        }
        let latency = LatencyPlan {
            buses,
            _charge: Some(charge),
        };
        Some(PreparedRouting {
            routes: self,
            latency,
            consumed: false,
        })
    }
}

impl Mixer {
    /// Install an already validated transaction without allocating, freeing or
    /// locking. Preserve history for unchanged edges and effect instances.
    pub fn apply_prepared_routing(&mut self, plan: &mut PreparedRouting) -> bool {
        if plan.consumed || self.config.audio.channels > 2 || !self.install_routes(&plan.routes) {
            return false;
        }
        for (next, old) in plan.latency.buses.iter_mut().zip(&mut self.latency.buses) {
            next.direct.preserve(&mut old.direct);
            next.parent.preserve(&mut old.parent);
            for (a, b) in next.bypass.iter_mut().zip(&mut old.bypass) {
                a.preserve(b);
            }
            // Both send lists are sorted by destination ID, independently of
            // the source's previous slot assignment.
            let mut prior = old.sends.iter_mut().peekable();
            for (id, line) in &mut next.sends {
                while prior.peek().is_some_and(|entry| entry.0 < *id) {
                    prior.next();
                }
                if let Some((_, previous)) = prior.next_if(|entry| entry.0 == *id) {
                    line.preserve(previous);
                }
            }
        }
        std::mem::swap(&mut self.latency, &mut plan.latency);
        plan.consumed = true;
        true
    }
}
