//! Indexed elevation rings. All sorting and onset detection run before publication.
use super::{HrirBank, MAX_HRIR_TAPS, Vec3};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

const ANGLE_EPS: f32 = 1e-5;

#[derive(Debug)]
pub(super) struct Grid {
    rings: Box<[Ring]>,
}

#[derive(Debug)]
struct Ring {
    elevation: f32,
    points: Box<[Point]>,
}

#[derive(Debug)]
struct Point {
    azimuth: f32,
    index: usize,
    ears: [Option<Arrival>; 2],
    // Difference between the correlation lag and the onset lag to the next azimuth.
    correction: [f64; 2],
}

type Neighbor<'a> = (&'a Point, f32, [f64; 2]);

#[derive(Debug)]
struct Arrival {
    time: f64,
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
fn refine(bank: &HrirBank, left: &Point, right: &Point, ear: usize) -> f64 {
    let (Some(a), Some(b)) = (&left.ears[ear], &right.ears[ear]) else {
        return 0.;
    };
    let taps = |p: &Point| {
        let m = &bank.points[p.index];
        &bank.taps[m.start..m.end]
    };
    let (x, y) = (taps(left), taps(right));
    let correlation = |lag: i32| -> f64 {
        let offset_x = (-lag).max(0) as usize;
        let offset_y = lag.max(0) as usize;
        x[offset_x.min(x.len())..]
            .iter()
            .zip(&y[offset_y.min(y.len())..])
            .map(|(l, r)| f64::from(l[ear]) * f64::from(r[ear]))
            .sum()
    };
    let predicted = b.time - a.time;
    let center = predicted.round() as i32;
    let radius = (bank.sample_rate as f64 * 0.0001).round().clamp(1., 16.) as i32;
    let mut best = center;
    let mut peak = correlation(center);
    for lag in center - radius..=center + radius {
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

impl Grid {
    pub(super) fn build(bank: &HrirBank) -> Result<Self, &'static str> {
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
        polar.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut rings = Vec::new();
        let mut remaining = polar.as_mut_slice();
        let mut has_ring = false;
        while let Some(&(elevation, ..)) = remaining.first() {
            let count = remaining.partition_point(|p| p.0 - elevation <= ANGLE_EPS);
            let (row, rest) = remaining.split_at_mut(count);
            remaining = rest;
            row.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
            if FRAC_PI_2 - elevation.abs() <= ANGLE_EPS {
                if count != 1 {
                    return Err("ambiguous HRIR pole");
                }
            } else {
                let mut previous = row[count - 1].1 - TAU;
                for &(_, az, ..) in row.iter() {
                    if count < 3 || az - previous > PI + ANGLE_EPS {
                        return Err("bilinear HRIR requires full azimuth rings");
                    }
                    previous = az;
                }
                has_ring = true;
            }
            let mut points: Box<[Point]> = row
                .iter()
                .map(|&(_, azimuth, index, times)| {
                    let ears = std::array::from_fn(|ear| {
                        let time = times[ear]?;
                        Some(Arrival {
                            time,
                            start: (time - earliest[ear]).ceil() as usize,
                            end: bank
                                .max_taps
                                .saturating_sub((latest[ear] - time).ceil() as usize),
                        })
                    });
                    Point {
                        azimuth,
                        index,
                        ears,
                        correction: [0.; 2],
                    }
                })
                .collect();
            if count > 1 {
                for i in 0..count {
                    points[i].correction = std::array::from_fn(|ear| {
                        refine(bank, &points[i], &points[(i + 1) % count], ear)
                    });
                }
            }
            rings.push(Ring { elevation, points });
        }
        if !has_ring {
            return Err("no HRIR azimuth ring");
        }
        Ok(Self {
            rings: rings.into_boxed_slice(),
        })
    }

    pub(super) fn resident_bytes(&self) -> usize {
        size_of::<Self>()
            + size_of_val(&*self.rings)
            + self
                .rings
                .iter()
                .map(|r| size_of_val(&*r.points))
                .sum::<usize>()
    }

    fn neighbors(&self, d: Vec3) -> [Neighbor<'_>; 4] {
        let (el, az) = angles(d);
        let i = self.rings.partition_point(|r| r.elevation < el);
        let lower = &self.rings[i.saturating_sub(1)];
        let upper = &self.rings[i.min(self.rings.len() - 1)];
        let t = fraction(lower.elevation, upper.elevation, el);
        let [a, b] = lower.pair(az, 1. - t);
        let [c, d] = upper.pair(az, t);
        [a, b, c, d]
    }

    pub(super) fn add_response(
        &self,
        bank: &HrirBank,
        direction: Vec3,
        weight: f32,
        dst: &mut [[f32; 2]; MAX_HRIR_TAPS],
    ) {
        let neighbors = self.neighbors(direction);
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
            for (point, w, correction) in neighbors {
                if w == 0. {
                    continue;
                }
                if let Some(arrival) = &point.ears[ear] {
                    let m = &bank.points[point.index];
                    arrival.add(
                        &bank.taps[m.start..m.end],
                        ear,
                        delay + correction[ear],
                        weight * w,
                        &mut dst[..bank.max_taps],
                    );
                }
            }
        }
    }
}

impl Ring {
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
        // Translate each contributor to the weighted ear arrival, splitting a
        // fractional shift between adjacent taps. Keep pre-roll and late taps
        // outside the common support at their original times. No gain is lost
        // at the kernel boundaries and support never changes between cells.
        let start = self.start.min(taps.len());
        let end = self.end.min(taps.len()).max(start);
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
