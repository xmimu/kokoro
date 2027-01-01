//! Indexed elevation rings. All sorting and onset detection run before publication.
mod sphere;
use super::{HrirBank, MAX_HRIR_TAPS, Vec3};
pub(super) use sphere::Sphere;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

const ANGLE_EPS: f32 = 1e-5;

#[derive(Debug)]
pub(super) struct Grid {
    rings: Box<[Ring]>,
    treble_gap: usize,
}

#[derive(Debug)]
struct Ring {
    elevation: f32,
    gain_skew: f32,
    // Elevation warp on an edge with a reflection-dominated pole.
    pole_warp: f32,
    guard_twist: bool,
    points: Box<[Point]>,
}

#[derive(Debug)]
struct Point {
    elevation: f32,
    azimuth: f32,
    index: usize,
    ears: [Option<Arrival>; 2],
    // Difference between the correlation lag and the onset lag to the next azimuth.
    correction: [f64; 2],
    // Relative lag correction to the next ring at this azimuth.
    vertical: [f64; 2],
    // Midpoint adjustment in samples to left minus right onset delay.
    itd_bend: f64,
    // Signed pair weight at the elevation midpoint. Positive filters the right ear.
    treble_weight: f32,
}

type Neighbor<'a> = (&'a Point, f32, [f64; 2]);

#[derive(Debug)]
struct Arrival {
    time: f64,
    peak_index: i32,
    energy: f64,
    cubic: f32,
    spare_start: bool,
    spare_end: bool,
    // This interval can move to any interpolated delay without clipping.
    start: usize,
    end: usize,
}

fn angles([x, y, z]: Vec3) -> (f32, f32) {
    let horizontal = x.hypot(z);
    let azimuth = if horizontal == 0. { 0. } else { x.atan2(-z) };
    (y.atan2(horizontal), azimuth)
}

// First crossing of -20 dB relative to the ear's peak. Interpolate against
// zero before the first sample so a translated impulse keeps the same offset.
fn onset(taps: &[[f32; 2]], ear: usize) -> Option<f64> {
    let peak = taps.iter().map(|v| v[ear].abs()).fold(0., f32::max);
    if peak == 0. {
        return None;
    }
    let threshold = f64::from(peak) * 0.1;
    let mut last = 0.;
    for (i, pair) in taps.iter().enumerate() {
        let next = f64::from(pair[ear].abs());
        if next >= threshold {
            return Some(i as f64 - 1. + (threshold - last) / (next - last));
        }
        last = next;
    }
    None
}

// A small early reflection can cross the onset threshold in just one of
// two adjacent measurements. Refine their relative delay by aligning the
// waveforms near the estimated lag. This search never runs on the mixer.
fn refine(bank: &HrirBank, left: &Point, right: &Point, ear: usize, vertical: bool) -> f64 {
    let (Some(a), Some(b)) = (&left.ears[ear], &right.ears[ear]) else {
        return 0.;
    };
    let taps = |p: &Point| {
        let m = &bank.points[p.index];
        &bank.taps[m.start..m.end]
    };
    let (x, y) = (taps(left), taps(right));
    let raw = |lag: i32| -> f64 {
        let offset_x = (-lag).max(0) as usize;
        let offset_y = lag.max(0) as usize;
        x[offset_x.min(x.len())..]
            .iter()
            .zip(&y[offset_y.min(y.len())..])
            .map(|(l, r)| f64::from(l[ear]) * f64::from(r[ear]))
            .sum()
    };
    let predicted = b.time - a.time;
    let mut center = predicted.round() as i32;
    const MAX_RADIUS: usize = 16;
    // Cover the full 100 us across rings (five lags at both 44.1 and
    // 48 kHz); keep the existing rounded horizontal search unchanged.
    let span = bank.sample_rate as f64 * 0.0001;
    let radius =
        if vertical { span.ceil() } else { span.round() }.clamp(1., MAX_RADIUS as f64) as i32;
    // A weak precursor crossing the threshold on only one side may
    // put the main wavefront outside the onset window. Check peak lag
    // and zero lag (nearby directions can also swap dominant peaks).
    // Recenter only for a stronger match with normalized correlation > 0.6.
    let scale = (a.energy * b.energy).sqrt();
    let best = |c| (c - radius..=c + radius).map(raw).fold(0., f64::max);
    for alternative in [b.peak_index - a.peak_index, 0] {
        if (alternative - center).abs() <= radius {
            continue;
        }
        let alt = best(alternative);
        if alt > 0.6 * scale && alt > best(center) {
            center = alternative;
        }
    }
    // At 48 kHz the three-sample difference has its first maximum at
    // 8 kHz. Cache enough lags for either filter and the parabolic fit.
    const MAX_WIDTH: usize = 8;
    let width = if vertical {
        (bank.sample_rate as f64 / 16000.)
            .round()
            .clamp(1., MAX_WIDTH as f64) as usize
    } else {
        1
    };
    let mut lags = [0.; 2 * (MAX_RADIUS + MAX_WIDTH + 1) + 1];
    let reach = if vertical {
        (2 * radius).min(MAX_RADIUS as i32)
    } else {
        radius
    };
    let halo = reach as usize + width + 1;
    let first = center - halo as i32;
    for (i, value) in lags[..2 * halo + 1].iter_mut().enumerate() {
        *value = raw(first + i as i32);
    }
    // A precursor can put the true peak outside the onset window. Only
    // widen the search for a strong match, using full (not overlap) energy
    // so that a tiny common tail cannot qualify. Keep the smoothed fit for
    // near-identical inputs and for dissimilar pinna responses.
    let mut emphasize = false;
    let mut search = radius;
    if vertical {
        let peak = lags[halo - reach as usize..=halo + reach as usize]
            .iter()
            .copied()
            .fold(0., f64::max);
        if peak > 0.8 * scale {
            search = reach;
            emphasize = peak < 0.98 * scale;
        }
    }
    let correlation = |lag: i32| {
        let i = (lag - first) as usize;
        if emphasize {
            // Correlate first differences separated by width samples.
            return 2. * lags[i] - lags[i - width] - lags[i + width];
        }
        let mut sum = width as f64 * lags[i];
        for k in 1..width {
            sum += (width - k) as f64 * (lags[i - k] + lags[i + k]);
        }
        sum
    };
    let mut best = center;
    let mut peak = correlation(center);
    for lag in center - search..=center + search {
        let value = correlation(lag);
        if value > peak {
            best = lag;
            peak = value;
        }
    }
    if peak <= 0. {
        return 0.;
    }
    // Parabolic refinement only at a local maximum.
    let (l, r) = (correlation(best - 1), correlation(best + 1));
    let sub = if peak > l && peak > r {
        0.5 * (r - l) / (2. * peak - l - r)
    } else {
        0.
    };
    f64::from(best) + sub - predicted
}

fn prepare(bank: &HrirBank, allow_edge_shift: bool) -> Vec<Point> {
    let mut polar = Vec::with_capacity(bank.directions());
    let mut earliest = [f64::INFINITY; 2];
    let mut latest = [f64::NEG_INFINITY; 2];
    for (index, (d, taps)) in bank.measurements().enumerate() {
        let (el, az) = angles(d);
        let times = std::array::from_fn::<_, 2, _>(|ear| {
            let time = onset(taps, ear)?;
            earliest[ear] = earliest[ear].min(time);
            latest[ear] = latest[ear].max(time);
            Some(time)
        });
        polar.push((el, az, index, times));
    }
    polar
        .into_iter()
        .map(|(elevation, azimuth, index, times)| {
            let ears = std::array::from_fn(|ear| {
                let time = times[ear]?;
                let m = &bank.points[index];
                let taps = &bank.taps[m.start..m.end];
                let peak_index = taps
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1[ear].abs().total_cmp(&b.1[ear].abs()))
                    .unwrap()
                    .0 as i32;
                let energy = taps.iter().map(|t| f64::from(t[ear]).powi(2)).sum();
                // Linear and four-point Lagrange delays have L1 gains of
                // 1 and at most 1.25. Keep the per-ear bound even for a
                // full-scale host bank. Taper cubic near the lateral axis,
                // where restoring treble can exaggerate head-shadow ILD.
                let l1 = taps.iter().map(|t| f64::from(t[ear]).abs()).sum::<f64>();
                let headroom = (4. * (16. / l1 - 1.)).clamp(0., 1.) as f32;
                let cubic = headroom.min(2. * (1. - m.direction[0].abs()).max(0.));
                let threshold = taps[peak_index as usize][ear].abs() * 0.1;
                Some(Arrival {
                    spare_start: allow_edge_shift && taps[0][ear].abs() < threshold,
                    spare_end: allow_edge_shift && taps[taps.len() - 1][ear].abs() < threshold,
                    time,
                    peak_index,
                    energy,
                    cubic,
                    start: (time - earliest[ear]).ceil() as usize,
                    end: bank
                        .max_taps
                        .saturating_sub((latest[ear] - time).ceil() as usize),
                })
            });
            Point {
                elevation,
                azimuth,
                index,
                ears,
                correction: [0.; 2],
                vertical: [0.; 2],
                itd_bend: 0.,
                treble_weight: 0.,
            }
        })
        .collect()
}

// Sample broadband ILD at a common azimuth on four equally spaced rings.
fn ring_ild(prev: &Ring, p: &Point, upper: &Ring, next: &Ring) -> Option<[f64; 4]> {
    let level =
        |q: &Point| Some(10. * (q.ears[0].as_ref()?.energy / q.ears[1].as_ref()?.energy).log10());
    let sample = |ring: &Ring| {
        let mut sum = 0.;
        for (q, w, _) in ring.pair(p.azimuth, 1.) {
            if w > 0. {
                sum += level(q)? * f64::from(w);
            }
        }
        Some(sum)
    };
    Some([sample(prev)?, level(p)?, sample(upper)?, sample(next)?])
}

// One confidence for the entire ring. A steeper change on the final
// interval to the pole suggests that a strong head shadow persists.
// Fade the taper out as the mean squared change rises from 1x to 1.5x.
fn polar_confidence(prev: &Ring, lower: &Ring, upper: &Ring, next: &Ring) -> f64 {
    let (mut inner, mut edge) = (0., 0.);
    for p in &lower.points {
        let Some([a, b, c, d]) = ring_ild(prev, p, upper, next) else {
            continue;
        };
        inner += (b - c).powi(2);
        edge += if prev.points.len() == 1 {
            (a - b).powi(2)
        } else {
            (c - d).powi(2)
        };
    }
    if inner == 0. {
        0.
    } else {
        (3. - 2. * edge / inner).clamp(0., 1.)
    }
}

// The midpoint residual of a quadratic is (B+C-A-D)/16. Use twice that
// residual at the filter peak since attenuation falls off on either side.
// Avoid extrapolating deep shadows and cap the combined correction at 3 dB.
fn midpoint_treble(prev: &Ring, p: &Point, upper: &Ring, next: &Ring, polar: f64) -> Option<f64> {
    let [a, b, c, d] = ring_ild(prev, p, upper, next)?;
    if b.abs().max(c.abs()) > 15. {
        return None;
    }
    let bend = (b + c - a - d) / 8.;
    // When both rings put the same ear in shadow and the outer slopes
    // predict a shallower shadow, the smoothing filter under-corrects.
    // Ramp the extra weight from 6 to 10 dB. Never deepen a shadow here.
    let shadow = if b * c > 0. && b * (a - b) > 0. && c * (d - c) > 0. {
        ((b.abs().min(c.abs()) - 6.) / 4.).clamp(0., 1.)
    } else {
        0.
    };
    // Near the pole, reduce the treble bias toward the wider ring
    // without changing DC gain or the timing weights. Scale the measured
    // gradient by the difference in projected ring radii.
    let taper = if polar > 0. {
        f64::from(p.elevation.cos() - upper.elevation.cos()) * (c - b) * polar
    } else {
        0.
    };
    Some(bend * (1. + 0.6 * shadow) + taper)
}

// Sample the FIR at a single frequency using Horner's rule on the unit circle.
fn response_at(taps: &[[f32; 2]], ear: usize, (sin, cos): (f64, f64)) -> (f64, f64) {
    let (mut re, mut im) = (0., 0.);
    for tap in taps.iter().rev() {
        (re, im) = (
            re * cos + im * sin + f64::from(tap[ear]),
            im * cos - re * sin,
        );
    }
    (re, im)
}

// Estimate excess treble loss from destructive interference after alignment.
// A large mid-band change with more similar treble levels distinguishes this
// case from a broadband gain change. Only the control thread evaluates spectra.
fn cancellation_db(bank: &HrirBank, lower: &Point, upper: &Point, ear: usize, delta: f64) -> f64 {
    let (Some(a), Some(b)) = (&lower.ears[ear], &upper.ears[ear]) else {
        return 0.;
    };
    let taps = |p: &Point| {
        let m = &bank.points[p.index];
        &bank.taps[m.start..m.end]
    };
    let lag = b.time - a.time + delta;
    let (lower, upper) = (taps(lower), taps(upper));
    // Midpoints of 250 Hz bins. Reject negligible bands and avoid computing
    // the upper octave unless the lower one differs by more than 3 dB.
    let energies = |band: std::ops::Range<i32>, treble: bool| {
        let (mut low, mut high, mut mixed) = (0., 0., 0.);
        for k in band {
            let omega =
                std::f64::consts::TAU * (2125. + 250. * f64::from(k)) / f64::from(bank.sample_rate);
            let phase = omega.sin_cos();
            let (x, y) = response_at(lower, ear, phase);
            let (u, v) = response_at(upper, ear, phase);
            low += x * x + y * y;
            high += u * u + v * v;
            if treble {
                // Advance the upper response by its relative lag.
                let (s, c) = (omega * lag).sin_cos();
                mixed += 0.25 * ((x + u * c - v * s).powi(2) + (y + v * c + u * s).powi(2));
            }
        }
        (low, high, mixed)
    };
    let contrast = |low: f64, high: f64| 10. * (low / high).log10();
    let audible = |low: f64, high: f64| low > a.energy * 1e-10 && high > b.energy * 1e-10;
    let (low, high, _) = energies(0..8, false);
    if !audible(low, high) {
        return 0.;
    }
    let mid = contrast(low, high);
    if mid.abs() <= 3. {
        return 0.;
    }
    let (low, high, mixed) = energies(8..24, true);
    if !audible(low, high) {
        return 0.;
    }
    let reference = (low * high).sqrt();
    let loss = 10. * (reference / mixed.max(reference * 1e-10)).log10();
    let high = contrast(low, high);
    let confidence = ((mid.abs() - high.abs().max(6.)) / 2.).clamp(0., 1.);
    let baseline = confidence * ((loss - 1.) * 0.75).clamp(0., 3.);
    // Opposing octave slopes can cancel even when their absolute contrasts
    // are similar. Require a large change in tilt and actual phase loss.
    if mid * high >= 0. {
        return baseline;
    }
    let tilt = ((mid - high).abs() - 9.).clamp(0., 1.);
    baseline.max(((loss - 0.5) * tilt).clamp(0., 3.))
}

// A late peak in both ears can come from the floor or a measurement rig.
// Do not extrapolate its apparent onset asymmetry away from the pole.
fn late_pole(ring: &Ring, rate: u32) -> bool {
    if ring.points.len() != 1 {
        return false;
    }
    let [Some(a), Some(b)] = &ring.points[0].ears else {
        return false;
    };
    f64::from(a.peak_index.min(b.peak_index)) - a.time.max(b.time) > 0.001 * f64::from(rate)
}

impl Grid {
    pub(super) fn build(bank: &HrirBank) -> Result<Self, &'static str> {
        let mut polar = prepare(bank, true);
        polar.sort_unstable_by(|a, b| a.elevation.total_cmp(&b.elevation));
        let mut rings = Vec::new();
        let mut remaining = polar.into_iter();
        let mut has_ring = false;
        while let Some(first) = remaining.as_slice().first() {
            let elevation = first.elevation;
            let count = remaining
                .as_slice()
                .partition_point(|p| p.elevation - elevation <= ANGLE_EPS);
            let mut row: Vec<_> = remaining.by_ref().take(count).collect();
            row.sort_unstable_by(|a, b| a.azimuth.total_cmp(&b.azimuth));
            if FRAC_PI_2 - elevation.abs() <= ANGLE_EPS {
                if count != 1 {
                    return Err("ambiguous HRIR pole");
                }
            } else {
                let mut previous = row[count - 1].azimuth - TAU;
                for p in &row {
                    let az = p.azimuth;
                    if count < 3 || az - previous > PI + ANGLE_EPS {
                        return Err("bilinear HRIR requires full azimuth rings");
                    }
                    previous = az;
                }
                has_ring = true;
            }
            let mut points: Box<[Point]> = row.into_boxed_slice();
            if count > 1 {
                for i in 0..count {
                    points[i].correction = std::array::from_fn(|ear| {
                        refine(bank, &points[i], &points[(i + 1) % count], ear, false)
                    });
                }
            }
            rings.push(Ring {
                elevation,
                gain_skew: 0.,
                pole_warp: 0.,
                guard_twist: false,
                points,
            });
        }
        if !has_ring {
            return Err("no HRIR azimuth ring");
        }
        // A symmetric pair at this spacing has its first attenuation
        // maximum near 6 kHz. Skip short inputs and low sample rates.
        let treble_gap = (bank.sample_rate as f64 / 12000.).round() as usize;
        let long_enough = bank.sample_rate >= 32000
            && bank
                .measurements()
                .all(|(_, taps)| taps.len() >= 8 * treble_gap);
        // Limit the fallback to a wide, regular polar cap. Narrow steps and
        // ordinary poles keep the original delay and correction tables.
        if long_enough && rings.len() >= 3 {
            let last = rings.len() - 1;
            for (pole, near, far, sign) in [(0, 1, 2, 1.), (last, last - 1, last - 2, -1.)] {
                if !late_pole(&rings[pole], bank.sample_rate) {
                    continue;
                }
                let span = (rings[pole].elevation - rings[near].elevation).abs();
                if !(PI / 12. - ANGLE_EPS..=PI / 6. + ANGLE_EPS).contains(&span)
                    || ((rings[near].elevation - rings[far].elevation).abs() - span).abs()
                        > ANGLE_EPS
                {
                    continue;
                }
                if rings[near]
                    .points
                    .iter()
                    .all(|p| p.ears.iter().all(Option::is_some))
                {
                    rings[pole.min(near)].pole_warp = sign;
                }
                rings[near.min(far)].guard_twist = true;
                let [Some(a), Some(b)] = &mut rings[pole].points[0].ears else {
                    continue;
                };
                // At the pole, a large onset difference despite a common late
                // peak suggests a unilateral early threshold crossing.
                if (a.time - b.time).abs() > 0.0002 * f64::from(bank.sample_rate) {
                    a.time = a.time.max(b.time);
                    b.time = a.time;
                }
            }
        }
        // Tabulate corrections at the lower ring's knots. Different azimuth
        // grids need no matching indices or additional callback lookups.
        for i in 0..rings.len() - 1 {
            let (before, rest) = rings.split_at_mut(i);
            let (lower, above) = rest.split_first_mut().unwrap();
            let upper = &above[0];
            let span = upper.elevation - lower.elevation;
            let wide = (PI / 12. - ANGLE_EPS..=PI / 6. + ANGLE_EPS).contains(&span);
            let spectral = long_enough && wide;
            // An isolated missing ring leaves closer measurements outside
            // the gap. Use equally spaced support for the curvature estimate
            // when available, without changing the pair mixed at render time.
            let spaced = if wide {
                Ring::at(before, lower.elevation - span)
                    .zip(Ring::at(&above[1..], upper.elevation + span))
            } else {
                None
            };
            let outer = spaced.or_else(|| before.last().zip(above.get(1)));
            let uniform = spaced.is_some();
            // At a pole all azimuths collapse to one sample. Avoid the
            // outer-slope and latitude biases when an entire wide step
            // reaches that single sample on a uniform four-ring grid.
            let polar = wide
                && uniform
                && outer
                    .is_some_and(|(prev, next)| prev.points.len() == 1 || next.points.len() == 1);
            if outer.is_some() && !polar && span <= PI / 6. + ANGLE_EPS {
                lower.gain_skew = lower.elevation.cos() - upper.elevation.cos();
            }
            let confidence = match outer {
                Some((prev, next)) if spectral && polar => {
                    polar_confidence(prev, lower, upper, next)
                }
                _ => 0.,
            };
            for point in &mut lower.points {
                let mut db = 0.;
                for (other, w, _) in upper.pair(point.azimuth, 1.) {
                    if w == 0. {
                        continue;
                    }
                    for ear in 0..2 {
                        let delta = refine(bank, point, other, ear, true);
                        point.vertical[ear] += f64::from(w) * delta;
                        if spectral {
                            let loss = cancellation_db(bank, point, other, ear, delta);
                            db += f64::from(w) * if ear == 0 { loss } else { -loss };
                        }
                    }
                }
                if let Some((prev, next)) = outer {
                    if spectral && uniform {
                        db += midpoint_treble(prev, point, upper, next, confidence)
                            .unwrap_or_default();
                    }
                    if !polar {
                        point.itd_bend = midpoint_bend(prev, point, lower.elevation, upper, next)
                            .unwrap_or_default();
                    }
                }
                // Combine in dB and apply the original limit once. The
                // callback still uses a single nonnegative smoothing filter.
                point.treble_weight =
                    (db.signum() * (1. - 10f64.powf(-db.abs().min(3.) / 20.)) * 0.25) as f32;
            }
        }
        Ok(Self {
            rings: rings.into_boxed_slice(),
            treble_gap,
        })
    }

    pub(super) fn heap_bytes(&self) -> usize {
        size_of_val(&*self.rings)
            + self
                .rings
                .iter()
                .map(|r| size_of_val(&*r.points))
                .sum::<usize>()
    }

    fn neighbors(&self, d: Vec3) -> ([Neighbor<'_>; 4], [f32; 2], f32) {
        let (el, az) = angles(d);
        let i = self.rings.partition_point(|r| r.elevation < el);
        let lower = &self.rings[i.saturating_sub(1)];
        let upper = &self.rings[i.min(self.rings.len() - 1)];
        let t = fraction(lower.elevation, upper.elevation, el);
        // Change only the arrival-time interpolation. The late pole's
        // timing weight falls quadratically with distance while its
        // amplitude and the measured filters retain the ordinary weights.
        let warp = lower.pole_warp * t * (1. - t);
        let [a, b] = lower.pair(az, 1.);
        let [c, d] = upper.pair(az, t);
        let mut neighbors = [a, b, c, d];
        neighbors[0].1 *= 1. - t;
        neighbors[1].1 *= 1. - t;
        if t > 0. && t < 1. {
            let t = f64::from(t);
            let mix = |x: f64, y: f64| x * f64::from(a.1) + y * f64::from(b.1);
            // Split 4t(1-t) times the midpoint correction equally between
            // the ears. Relative alignment within each ear is unchanged.
            let bend = 2. * t * (1. - t) * mix(a.0.itd_bend, b.0.itd_bend);
            for ear in 0..2 {
                let delta = mix(a.0.vertical[ear], b.0.vertical[ear]);
                // Opposing horizontal lag corrections can put the two
                // interpolated rings in antiphase. Fade the extra shifts
                // toward onset alignment only inside the four-point cell.
                if lower.guard_twist {
                    let x = a.0.correction[ear];
                    let y = c.0.correction[ear];
                    let gap = self.treble_gap as f64;
                    if x * y < 0. && x.abs().min(y.abs()) >= 0.5 * gap && (x - y).abs() > 1.5 * gap
                    {
                        // Product of 4u(1-u) along all three coordinates.
                        // c and d already contain an elevation factor t.
                        let fade = 64. * f64::from(a.1 * b.1 * c.1 * d.1) * (1. - t) / t;
                        for (_, _, correction) in &mut neighbors {
                            correction[ear] *= 1. - fade.min(1.);
                        }
                    }
                }
                let mut shift = if ear == 0 { bend } else { -bend };
                if warp != 0. {
                    let time = |p: &Point| p.ears[ear].as_ref().map_or(0., |x| x.time);
                    let low = mix(time(a.0), time(b.0));
                    let high = (time(c.0) * f64::from(c.1) + time(d.0) * f64::from(d.1)) / t;
                    shift += f64::from(warp) * (high - low);
                }
                // Apply the relative alignment around this target arrival.
                for (index, (_, _, correction)) in neighbors.iter_mut().enumerate() {
                    let relative = if index < 2 { t } else { t - 1. };
                    correction[ear] += shift + delta * relative;
                }
            }
        }
        let skew = lower.gain_skew;
        let treble_weight = 4. * t * (1. - t) * (a.0.treble_weight * a.1 + b.0.treble_weight * b.1);
        (
            neighbors,
            [1. + t * skew, 1. - (1. - t) * skew],
            treble_weight,
        )
    }

    pub(super) fn add_response(
        &self,
        bank: &HrirBank,
        direction: Vec3,
        weight: f32,
        dst: &mut [[f32; 2]; MAX_HRIR_TAPS],
    ) {
        let (neighbors, gains, treble_weight) = self.neighbors(direction);
        let gains = [gains[0], gains[0], gains[1], gains[1]];
        if treble_weight == 0. {
            return mix(bank, neighbors, gains, weight, dst);
        }
        // Filter only this contribution. The caller may already have
        // accumulated other sources in dst.
        let mut scratch = [[0.; 2]; MAX_HRIR_TAPS];
        mix(bank, neighbors, gains, weight, &mut scratch);
        // Each pair exchanges equal amounts, including at the edges.
        // Symmetric nonnegative weights preserve DC and cannot raise L1.
        let gap = self.treble_gap;
        let ear = usize::from(treble_weight > 0.);
        for i in 0..bank.max_taps {
            dst[i][0] += scratch[i][0];
            dst[i][1] += scratch[i][1];
            if i >= gap {
                let diff = treble_weight.abs() * (scratch[i][ear] - scratch[i - gap][ear]);
                dst[i][ear] -= diff;
                dst[i - gap][ear] += diff;
            }
        }
    }
}

fn mix<const N: usize>(
    bank: &HrirBank,
    neighbors: [Neighbor<'_>; N],
    gains: [f32; N],
    weight: f32,
    dst: &mut [[f32; 2]; MAX_HRIR_TAPS],
) {
    for ear in 0..2 {
        // Silent ears contribute zero gain and have no arrival time.
        let mut sum = 0.;
        let mut delay = 0.;
        for (point, w, _) in neighbors {
            if let Some(arrival) = &point.ears[ear] {
                sum += f64::from(w);
                delay += f64::from(w) * arrival.time;
            }
        }
        if sum == 0. {
            continue;
        }
        let delay = delay / sum;
        for (index, (point, w, correction)) in neighbors.into_iter().enumerate() {
            if w == 0. {
                continue;
            }
            if let Some(arrival) = &point.ears[ear] {
                let m = &bank.points[point.index];
                arrival.add(
                    &bank.taps[m.start..m.end],
                    ear,
                    delay + correction[ear],
                    weight * w * gains[index],
                    &mut dst[..bank.max_taps],
                );
            }
        }
    }
}

// Empirical second-order correction for interior rings. The lateral
// projection varies as cos(elevation), so averaging endpoints at ±h
// underestimates its midpoint by ~h²/2. Account for the measured trend
// toward the poles using an outer secant weighted by tan(elevation/2).
// Bound the model for sparse grids and leave constant ITDs unchanged.
fn midpoint_bend(before: &Ring, point: &Point, el: f32, upper: &Ring, after: &Ring) -> Option<f64> {
    let itd = |p: &Point| Some(p.ears[0].as_ref()?.time - p.ears[1].as_ref()?.time);
    let sample = |ring: &Ring| {
        let mut sum = 0.;
        for (p, w, _) in ring.pair(point.azimuth, 1.) {
            if w > 0. {
                sum += f64::from(w) * itd(p)?;
            }
        }
        Some(sum)
    };
    let a = sample(before)?;
    let b = itd(point)?;
    let c = sample(upper)?;
    let d = sample(after)?;
    let slope = (d - a) / f64::from(after.elevation - before.elevation);
    let half = f64::from(upper.elevation - el).min(std::f64::consts::FRAC_PI_6) * 0.5;
    let mid = f64::from(upper.elevation + el) * 0.5;
    let bend = half * half * ((b + c) * 0.25 - 2. * (mid * 0.5).tan() * slope);
    let limit = (a.max(b).max(c).max(d) - a.min(b).min(c).min(d)) * 0.25;
    Some(bend.clamp(-limit, limit))
}

impl Ring {
    fn at(rings: &[Self], elevation: f32) -> Option<&Self> {
        let i = rings.partition_point(|r| r.elevation < elevation - ANGLE_EPS);
        rings
            .get(i)
            .filter(|r| (r.elevation - elevation).abs() <= ANGLE_EPS)
    }

    fn pair(&self, mut az: f32, weight: f32) -> [Neighbor<'_>; 2] {
        let n = self.points.len();
        let i = self.points.partition_point(|p| p.azimuth < az);
        let left = &self.points[(i + n - 1) % n];
        let right = &self.points[i % n];
        if i == 0 {
            az += TAU;
        }
        let end = if i == 0 || i == n {
            right.azimuth + TAU
        } else {
            right.azimuth
        };
        let t = if n == 1 {
            0.
        } else {
            fraction(left.azimuth, end, az)
        };
        // Equal and opposite weighted shifts keep the interpolated arrival
        // and go to zero on the active contributor at a measured azimuth.
        [
            (
                left,
                weight * (1. - t),
                left.correction.map(|d| d * f64::from(t)),
            ),
            (
                right,
                weight * t,
                left.correction.map(|d| d * (f64::from(t) - 1.)),
            ),
        ]
    }
}

// Snap to measured directions, including the two equivalent ±π endpoints.
fn fraction(start: f32, end: f32, angle: f32) -> f32 {
    if start == end || angle - start <= ANGLE_EPS {
        0.
    } else if end - angle <= ANGLE_EPS {
        1.
    } else {
        (angle - start) / (end - start)
    }
}

impl Arrival {
    fn add(&self, taps: &[[f32; 2]], ear: usize, delay: f64, gain: f32, dst: &mut [[f32; 2]]) {
        // Translate to the weighted ear arrival. Keep pre-roll and late
        // taps outside the common support at their original times.
        // Correlation can move an extreme onset beyond the onset range.
        // Only in that direction, leave one weak boundary tap stationary
        // to free one sample of travel. Strong boundary taps stay protected.
        let mut start = self.start.min(taps.len());
        if start == 0 && delay < self.time && self.spare_start {
            start = 1;
        }
        let mut end = self.end.min(taps.len()).max(start);
        if end == dst.len() && delay > self.time && self.spare_end && end > start {
            end -= 1;
        }
        for (out, tap) in dst[..start].iter_mut().zip(&taps[..start]) {
            out[ear] += tap[ear] * gain;
        }
        for (out, tap) in dst[end..].iter_mut().zip(&taps[end..]) {
            out[ear] += tap[ear] * gain;
        }
        if start == end {
            return;
        }
        let offset = (delay - self.time).clamp(-(start as f64), (dst.len() - end) as f64);
        let first = (start as isize + offset.floor() as isize) as usize;
        let frac = (offset - offset.floor()) as f32;
        let core = &taps[start..end];
        // Both kernels have unit DC and the same first moment. Use the
        // two-tap form for short responses and at the buffer edges. At an
        // integer offset the two forms coincide, including at the boundary.
        if first > 0
            && first + core.len() + 1 < dst.len()
            && frac > 0.
            && core.len() >= 8
            && self.cubic > 0.
        {
            let q = self.cubic * frac * (1. - frac) / 6.;
            let a = q * (2. - frac);
            let b = q * (1. + frac);
            let coeff = [-a, 1. - frac + 2. * a - b, frac + 2. * b - a, -b];
            accumulate(&mut dst[first - 1..], core, ear, coeff.map(|w| w * gain));
            return;
        }
        if frac > 0. && core.len() >= 4 {
            accumulate(
                &mut dst[first..],
                core,
                ear,
                [gain * (1. - frac), gain * frac],
            );
        } else {
            for (out, tap) in dst[first..].iter_mut().zip(core) {
                out[ear] += tap[ear] * (gain * (1. - frac));
            }
            if frac > 0. {
                for (out, tap) in dst[first + 1..].iter_mut().zip(core) {
                    out[ear] += tap[ear] * (gain * frac);
                }
            }
        }
    }
}

// Combine the shifted copies of one ear in a single pass. Preserve the
// addition order of the polyphase taps, including both ends of the response.
fn accumulate<const K: usize>(dst: &mut [[f32; 2]], core: &[[f32; 2]], ear: usize, w: [f32; K]) {
    let n = core.len();
    for (k, &gain) in w.iter().enumerate() {
        for i in k..K - 1 {
            dst[i][ear] += core[i - k][ear] * gain;
        }
        for i in n..n + k {
            dst[i][ear] += core[i - k][ear] * gain;
        }
    }
    for (out, source) in dst[K - 1..n].iter_mut().zip(core.windows(K)) {
        let mut value = out[ear];
        for k in 0..K {
            value += source[K - k - 1][ear] * w[k];
        }
        out[ear] = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HrirDirection;

    #[test]
    fn combined_shifts_preserve_scalar_addition_order_and_edges() {
        fn compare<const K: usize>(weights: [f32; K], len: usize) {
            let source: Vec<_> = (0..len)
                .map(|i| {
                    let (l, r) = (i as f32 * 0.37).sin_cos();
                    [l, r]
                })
                .collect();
            for ear in [0, 1] {
                let mut expected = vec![[0.25, -0.37]; len + K - 1];
                let mut actual = expected.clone();
                for (offset, gain) in weights.iter().enumerate() {
                    for (out, x) in expected[offset..].iter_mut().zip(&source) {
                        out[ear] += x[ear] * gain;
                    }
                }
                accumulate(&mut actual, &source, ear, weights);
                assert_eq!(actual, expected);
            }
        }
        for len in [4, 8, 127, 128, 166, 253] {
            compare([0.31, 0.69], len);
            compare([-0.06, 0.56, 0.56, -0.06], len);
        }
    }

    #[test]
    fn late_polar_caps_keep_exact_knots_and_continuous_cell_edges() {
        let mut direct = [0.; 128];
        direct[10] = 1.;
        let mut early = [0.; 128];
        early[12] = 0.2;
        early[100] = 1.;
        let mut late = [0.; 128];
        late[30] = 0.2;
        late[100] = 1.;
        let direction = |elevation: f32, azimuth: f32| {
            let (y, r) = elevation.to_radians().sin_cos();
            let (x, z) = azimuth.to_radians().sin_cos();
            [r * x, y, -r * z]
        };
        for sign in [-1., 1.] {
            let mut rows = vec![HrirDirection {
                direction: [0., sign, 0.],
                left: &early,
                right: &late,
            }];
            for el in [70., 50.] {
                for az in [0., 90., 180., 270.] {
                    rows.push(HrirDirection {
                        direction: direction(el * sign, az),
                        left: &direct,
                        right: &direct,
                    });
                }
            }
            let bank = HrirBank::new(48000, &rows).unwrap();
            let mut grid = Grid::build(&bank).unwrap();
            let edge = usize::from(sign > 0.);
            let inner = 1 - edge;
            assert_eq!(grid.rings[edge].pole_warp, -sign);
            assert!(grid.rings[inner].guard_twist);
            // Force opposing horizontal alignment between the two rings.
            for (i, ring) in grid.rings.iter_mut().enumerate() {
                if ring.points.len() > 1 {
                    for p in &mut ring.points {
                        p.correction[0] = if i == inner { 5. } else { -5. };
                    }
                }
            }
            let render = |d| {
                let mut taps = [[0.; 2]; MAX_HRIR_TAPS];
                grid.add_response(&bank, d, 1., &mut taps);
                taps
            };
            for (d, samples) in bank.measurements() {
                assert_eq!(&render(d)[..samples.len()], samples);
            }
            for (el, az, de, da) in [
                (60., 0., 0., 0.001),
                (60., 180., 0., 0.001),
                (70., 45., 0.001, 0.),
                (90., 45., 0.001, 0.),
            ] {
                let left = render(direction(sign * (el - de), az - da));
                let right = render(direction(sign * (el + de), az + da));
                for (a, b) in left.iter().flatten().zip(right.iter().flatten()) {
                    assert!((a - b).abs() < 0.005, "{sign} {el} {az}: {a} vs {b}");
                }
            }
        }
    }

    #[test]
    fn isolated_gap_uses_a_full_step_on_both_sides_for_curvature() {
        let mut unit = [0.; 64];
        unit[12] = 1.;
        let half = unit.map(|v| v * 0.5);
        let weight = |levels: &[i32]| {
            let mut rows = Vec::new();
            for &degrees in levels {
                let (y, radius) = (degrees as f32).to_radians().sin_cos();
                for i in 0..4 {
                    let (x, z) = (i as f32 * FRAC_PI_2).sin_cos();
                    rows.push(HrirDirection {
                        direction: [radius * x, y, -radius * z],
                        left: &unit,
                        right: if degrees.abs() == 30 { &half } else { &unit },
                    });
                }
            }
            let bank = HrirBank::new(48000, &rows).unwrap();
            let grid = Grid::build(&bank).unwrap();
            let lower = Ring::at(&grid.rings, (-10_f32).to_radians()).unwrap();
            lower.points[0].treble_weight
        };
        let expected = weight(&[-30, -10, 10, 30]);
        assert!(expected < 0.);
        assert_eq!(weight(&[-30, -20, -10, 10, 20, 30]), expected);
        assert_eq!(weight(&[-30, -20, -10, 10, 20]), 0.);
        assert_eq!(weight(&[-30, -20, -10, 0, 10, 20, 30]), 0.);
    }

    #[test]
    fn cancellation_uses_aligned_phase_and_rejects_uniform_gain_changes() {
        // Two orthogonal frequencies on the half-bin grid. The second signal has
        // a weaker mid band and arrives three samples later.
        let wave = |delay: usize, mid: f32, high: f32| {
            let mut taps = [0.; 200];
            for i in 0..192 {
                let phase = std::f32::consts::TAU * i as f32 / 192.;
                taps[delay + i] = (mid * (12.5 * phase).cos() + high * (24.5 * phase).cos()) / 64.;
            }
            taps
        };
        let first = wave(0, 1., 1.);
        let loss = |mid, high| {
            let second = wave(3, mid, high);
            let bank = HrirBank::new(
                48000,
                &[
                    HrirDirection {
                        direction: [0., 0., -1.],
                        left: &first,
                        right: &first,
                    },
                    HrirDirection {
                        direction: [0., 1., 0.],
                        left: &second,
                        right: &second,
                    },
                ],
            )
            .unwrap();
            let p = prepare(&bank, true);
            let offset =
                3. - (p[1].ears[0].as_ref().unwrap().time - p[0].ears[0].as_ref().unwrap().time);
            cancellation_db(&bank, &p[0], &p[1], 0, offset)
        };
        assert_eq!(loss(0.25, -1.), 3.);
        assert_eq!(loss(0.25, 1.), 0.);
        assert!(loss(0.25, -0.25) < 1e-4);
        assert_eq!(loss(0.25, 0.25), 0.);
    }
}
