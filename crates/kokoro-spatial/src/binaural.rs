use super::{Vec3, dot, normalize};

mod grid;

/// Limits for the direct FIR renderer. Responses are never silently truncated.
pub const MAX_HRIR_TAPS: usize = 256;
/// Maximum number of measured directions in one bank.
pub const MAX_HRIR_DIRECTIONS: usize = 2048;

/// One host-decoded measurement. `direction` points from the head towards the
/// source (+X right, +Y up, −Z front). The two channels share a time origin.
#[derive(Clone, Copy, Debug)]
pub struct HrirDirection<'a> {
    pub direction: Vec3,
    pub left: &'a [f32],
    pub right: &'a [f32],
}

#[derive(Debug)]
struct Measurement {
    direction: Vec3,
    start: usize,
    end: usize,
}

#[derive(Debug)]
enum Interpolation {
    Rings(grid::Grid),
    Spherical(grid::Sphere),
}

/// Immutable, sample-rate-specific stereo impulse responses. Construct on the host.
#[derive(Debug)]
pub struct HrirBank {
    sample_rate: u32,
    max_taps: usize,
    points: Box<[Measurement]>,
    taps: Box<[[f32; 2]]>,
    grid: Option<Box<Interpolation>>,
}

impl HrirBank {
    /// Validates and copies borrowed arrays. Each ear's absolute coefficient
    /// sum is limited to 16; a silent single ear is allowed.
    pub fn new(sample_rate: u32, measurements: &[HrirDirection<'_>]) -> Result<Self, &'static str> {
        if sample_rate == 0 || !(1..=MAX_HRIR_DIRECTIONS).contains(&measurements.len()) {
            return Err("invalid HRIR sample rate or direction count");
        }
        let mut points: Vec<Measurement> = Vec::with_capacity(measurements.len());
        let mut taps = Vec::new();
        let mut max_taps = 0;
        for m in measurements {
            let direction = normalize(m.direction).ok_or("invalid HRIR direction")?;
            if points
                .iter()
                .any(|p| dot(p.direction, direction) >= 1. - 1e-6)
            {
                return Err("duplicate HRIR direction");
            }
            if m.left.len() != m.right.len() || !(1..=MAX_HRIR_TAPS).contains(&m.left.len()) {
                return Err("invalid HRIR length");
            }
            let norm = |x: &[f32]| x.iter().map(|s| s.abs()).sum::<f32>();
            let (left, right) = (norm(m.left), norm(m.right));
            if !(left <= 16. && right <= 16. && left + right > 0.) {
                return Err("invalid HRIR coefficients");
            }
            let start = taps.len();
            taps.extend(m.left.iter().zip(m.right).map(|(&l, &r)| [l, r]));
            points.push(Measurement {
                direction,
                start,
                end: taps.len(),
            });
            max_taps = max_taps.max(m.left.len());
        }
        Ok(Self {
            sample_rate,
            max_taps,
            points: points.into_boxed_slice(),
            taps: taps.into_boxed_slice(),
            grid: None,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn max_taps(&self) -> usize {
        self.max_taps
    }
    pub fn directions(&self) -> usize {
        self.points.len()
    }

    /// Prepare time-aligned bilinear rendering on the control thread.
    ///
    /// Requires at least one full azimuth ring. Rings can have different
    /// spacing and measured poles are optional. Elevations outside the measured
    /// range clamp to its edge. On failure the bank remains unchanged.
    /// [`Self::nearest`] always returns the unmodified nearest measurement.
    pub fn enable_bilinear_interpolation(&mut self) -> Result<(), &'static str> {
        if !matches!(self.grid.as_deref(), Some(Interpolation::Rings(_))) {
            self.grid = Some(Box::new(Interpolation::Rings(grid::Grid::build(self)?)));
        }
        Ok(())
    }

    /// Build a time-aligned spherical triangle index on the control thread.
    /// Requires a 3D convex hull strictly enclosing the listener. Unsampled
    /// caps are spanned by triangles. Failure preserves the current mode.
    pub fn enable_spherical_interpolation(&mut self) -> Result<(), &'static str> {
        if !matches!(self.grid.as_deref(), Some(Interpolation::Spherical(_))) {
            self.grid = Some(Box::new(Interpolation::Spherical(grid::Sphere::build(
                self,
            )?)));
        }
        Ok(())
    }

    /// Normalized directions and stereo taps in input order, for offline verification.
    pub fn measurements(&self) -> impl ExactSizeIterator<Item = (Vec3, &[[f32; 2]])> {
        self.points
            .iter()
            .map(|p| (p.direction, &self.taps[p.start..p.end]))
    }

    /// Heap payload only, excluding the inline bank header.
    pub fn resident_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.points)
            + std::mem::size_of_val(&*self.taps)
            + self.grid.as_deref().map_or(0, |g| {
                size_of::<Interpolation>()
                    + match g {
                        Interpolation::Rings(r) => r.heap_bytes(),
                        Interpolation::Spherical(s) => s.heap_bytes(),
                    }
            })
    }

    /// Nearest angular measurement; input order breaks ties.
    pub fn nearest(&self, direction: Vec3) -> &[[f32; 2]] {
        let mut best = &self.points[0];
        let mut score = dot(best.direction, direction);
        for p in &self.points[1..] {
            let next = dot(p.direction, direction);
            if next > score {
                best = p;
                score = next;
            }
        }
        &self.taps[best.start..best.end]
    }
}

/// Global stereo rendering mode for positioned voices.
#[derive(Default, Debug)]
pub enum BinauralMode {
    /// Original stereo panning, no convolution buffers.
    #[default]
    Off,
    /// Synthetic lateral delay, head shadow and elevation-dependent reflection.
    Parametric,
    /// Measured or synthetic HRIRs provided by the host at the engine rate.
    Hrir(HrirBank),
}

impl BinauralMode {
    /// Worst-case stereo tap pairs per positioned voice per output frame.
    pub fn max_taps(&self, sample_rate: u32) -> Result<usize, &'static str> {
        match self {
            Self::Off => Ok(0),
            Self::Hrir(bank) if bank.sample_rate == sample_rate => Ok(bank.max_taps),
            Self::Hrir(_) => Err("HRIR sample rate must match the engine"),
            Self::Parametric => {
                let n = (sample_rate as f32 * 0.00063).ceil() as usize + 2;
                if sample_rate == 0 || n > MAX_HRIR_TAPS {
                    return Err("unsupported binaural sample rate");
                }
                Ok(n)
            }
        }
    }

    /// Add a listener's weighted stereo impulse response into a fixed kernel.
    /// Call `max_taps` when preparing the mode. Invalid rates contribute nothing.
    pub fn add_response(
        &self,
        sample_rate: u32,
        direction: Vec3,
        weight: f32,
        dst: &mut [[f32; 2]; MAX_HRIR_TAPS],
    ) -> usize {
        let Ok(limit) = self.max_taps(sample_rate) else {
            return 0;
        };
        match self {
            Self::Off => 0,
            Self::Hrir(bank) => {
                if let Some(grid) = &bank.grid {
                    match grid.as_ref() {
                        Interpolation::Rings(r) => r.add_response(bank, direction, weight, dst),
                        Interpolation::Spherical(s) => s.add_response(bank, direction, weight, dst),
                    }
                    return limit;
                }
                let taps = bank.nearest(direction);
                for (pair, h) in dst.iter_mut().zip(taps) {
                    pair[0] += h[0] * weight;
                    pair[1] += h[1] * weight;
                }
                taps.len()
            }
            Self::Parametric => {
                // A compact synthetic model, without measured data. The far
                // ear lags by at most 630 µs and loses high frequencies. A
                // short reflection varies with elevation and front/back.
                let [x, y, z] = direction.map(|v| v.clamp(-1., 1.));
                let mut len = 1;
                for (ear, side) in [-x, x].into_iter().enumerate() {
                    let far = (-side).max(0.);
                    let delay = (sample_rate as f32 * 0.00063) * far;
                    let i = delay.floor() as usize;
                    let frac = delay.fract();
                    let gain = weight * std::f32::consts::FRAC_1_SQRT_2 * (1. + 0.35 * side);
                    let shadow = 0.38 * far + 0.1 * z.max(0.);
                    let reflection = 0.12 * y + 0.08 * z.max(0.);
                    let echo = ((sample_rate as f32 * 0.00014).round() as usize).max(1);
                    for (offset, amount) in [(i, 1. - frac), (i + 1, frac)] {
                        if amount == 0. {
                            continue;
                        }
                        let direct = gain * amount * (1. - reflection);
                        dst[offset][ear] += direct * (1. - shadow);
                        dst[offset + 1][ear] += direct * shadow;
                        len = len.max(offset + 1 + usize::from(shadow != 0.));
                    }
                    if reflection != 0. {
                        dst[echo][ear] += gain * reflection;
                        len = len.max(echo + 1);
                    }
                }
                debug_assert!(len <= limit);
                len
            }
        }
    }
}
