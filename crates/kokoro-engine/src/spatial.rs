use crate::voice::{SpatialPosition, Voice};
use kokoro_dsp::SmoothedValue;
use kokoro_mixer::Mixer;
use kokoro_spatial::{
    MAX_LISTENERS, ReverbZone, SpatialListener, SpatialMix, Vec3, spatialize_listeners,
};
use kokoro_types::{AudioBuffer, BusId, EmitterId};

/// Maximum number of spherical regions sharing one wet return.
pub const MAX_REVERB_ZONES: usize = 8;

/// A host ray-test result, timestamped when the measurement was taken.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Occlusion {
    /// Engine sample clock (`EngineControl::sample_position`), not wall time.
    pub sample_frame: u64,
    /// Linear obstruction: 0 is clear, 1 fully blocks the signal.
    pub amount: f32,
}

pub(crate) struct Listeners {
    pub views: [SpatialListener; MAX_LISTENERS],
    pub count: usize,
}

impl Listeners {
    pub fn new(listeners: &[SpatialListener]) -> Self {
        let mut views = [SpatialListener::default(); MAX_LISTENERS];
        views[..listeners.len()].copy_from_slice(listeners);
        Self {
            views,
            count: listeners.len(),
        }
    }
}

#[derive(Default)]
struct Emitter {
    position: Option<Vec3>,
    velocity: Vec3,
    occlusion: [Occlusion; MAX_LISTENERS],
}

pub(crate) struct SpatialScene {
    pub listeners: Listeners,
    // Dense and sorted: IDs are monotonic but can outgrow capacity after churn.
    emitters: Vec<(EmitterId, Emitter)>,
    pub zones: Box<[ReverbZone]>,
    pub return_bus: Option<BusId>,
}

impl SpatialScene {
    pub fn new(capacity: usize) -> Self {
        Self {
            listeners: Listeners::new(&[SpatialListener::default()]),
            emitters: Vec::with_capacity(capacity),
            zones: Box::default(),
            return_bus: None,
        }
    }

    fn index(&self, id: EmitterId) -> Result<usize, usize> {
        self.emitters.binary_search_by_key(&id, |entry| entry.0)
    }

    fn emitter_mut(&mut self, id: EmitterId) -> &mut Emitter {
        let i = self.index(id).unwrap_or_else(|i| {
            // Control validates capacity and publishes removals before reuse.
            assert!(self.emitters.len() < self.emitters.capacity());
            self.emitters.insert(i, (id, Emitter::default()));
            i
        });
        &mut self.emitters[i].1
    }

    pub fn set_motion(&mut self, id: EmitterId, position: Vec3, velocity: Vec3) {
        let emitter = self.emitter_mut(id);
        emitter.position = Some(position);
        emitter.velocity = velocity;
    }

    pub fn set_occlusion(&mut self, id: EmitterId, listener: usize, result: Occlusion) {
        let current = &mut self.emitter_mut(id).occlusion[listener];
        if result.sample_frame >= current.sample_frame {
            *current = result;
        }
    }

    pub fn remove(&mut self, id: EmitterId) -> Vec3 {
        self.index(id)
            .ok()
            .and_then(|i| self.emitters.remove(i).1.position)
            .unwrap_or(self.listeners.views[0].camera.position)
    }

    fn emitter(&self, id: EmitterId) -> Option<&Emitter> {
        self.index(id).ok().map(|i| &self.emitters[i].1)
    }

    pub fn position(&self, id: EmitterId) -> Vec3 {
        self.emitter(id)
            .and_then(|e| e.position)
            .unwrap_or(self.listeners.views[0].camera.position)
    }

    pub fn target(&self, voice: &Voice) -> SpatialTarget {
        let (position, velocity, occlusion) = match voice.spatial_position {
            SpatialPosition::None => return SpatialTarget::UNITY,
            SpatialPosition::Fixed(p) => (p, [0.; 3], [0.; MAX_LISTENERS]),
            SpatialPosition::Emitter(id) => {
                let default = Emitter::default();
                let emitter = self.emitter(id).unwrap_or(&default);
                (
                    emitter
                        .position
                        .unwrap_or(self.listeners.views[0].camera.position),
                    emitter.velocity,
                    emitter.occlusion.map(|r| r.amount),
                )
            }
        };
        let mix = spatialize_listeners(
            &self.listeners.views[..self.listeners.count],
            position,
            velocity,
            &occlusion,
            &voice.event.as_ref().expect("active voice").spatial.config,
        );
        let wet = self
            .zones
            .iter()
            .map(|z| z.send_at(position))
            .fold(0., f32::max);
        SpatialTarget { mix, wet }
    }

    pub fn wet_bus(&self, voice: &Voice) -> Option<BusId> {
        self.return_bus
            .filter(|&bus| voice.spatial_enabled && bus != voice.bus)
    }

    pub fn gains(&self, voice: &Voice, virtualized: bool) -> SpatialGains {
        voice
            .spatial_gains
            .retarget(self.target(voice), virtualized || !voice.has_started)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SpatialTarget {
    pub mix: SpatialMix,
    wet: f32,
}

impl SpatialTarget {
    const UNITY: Self = Self {
        mix: SpatialMix {
            gain: 1.,
            left_gain: 1.,
            right_gain: 1.,
            pitch: 1.,
        },
        wet: 0.,
    };
}

/// Pre-pan amplitude bounds the power of the two interpolated ear gains.
/// The wet send is post-voice, so both routes share that attenuation.
#[derive(Clone, Copy)]
pub(crate) struct SpatialGains {
    pub direct: SmoothedValue,
    wet: SmoothedValue,
}

impl SpatialGains {
    pub fn new(rate: u32) -> Self {
        Self {
            direct: SmoothedValue::new(1., rate, 5.),
            wet: SmoothedValue::new(0., rate, 5.),
        }
    }

    pub fn retarget(mut self, target: SpatialTarget, immediate: bool) -> Self {
        if immediate {
            self.direct.set_immediate(target.mix.gain);
            self.wet.set_immediate(target.wet);
        } else {
            self.direct.set_target(target.mix.gain);
            self.wet.set_target(target.wet);
        }
        self
    }

    pub fn route(&self, mixer: &Mixer, dry: BusId, wet: Option<BusId>, after: usize) -> f32 {
        let dry = mixer.estimated_route_gain_after(dry, after);
        let send = self.wet.upper_bound_after(after);
        if let Some(bus) = wet
            && send > 0.
        {
            return dry + send * mixer.estimated_route_gain_after(bus, after);
        }
        dry
    }

    /// The dry signal has already been consumed; reuse the scratch in place.
    pub fn send(&mut self, buffer: &mut AudioBuffer, frames: usize, mixer: &mut Mixer, bus: BusId) {
        if self.wet.upper_bound_after(0) == 0. {
            return;
        }
        for frame in 0..frames {
            let gain = self.wet.next();
            for ch in 0..buffer.channels() as usize {
                *buffer.sample_mut(ch, frame) *= gain;
            }
        }
        mixer.add_to_bus(bus, buffer, frames);
    }
}
