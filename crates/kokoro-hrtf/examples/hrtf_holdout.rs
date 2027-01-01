//! Withhold alternating azimuths, entire interior rings or scattered measurements.
//! Pipe the resulting JSON lines to tools/hrtf/metrics.py for a paired comparison.
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection, MAX_HRIR_TAPS};
use serde_json::json;
use std::io::{BufWriter, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected a .khrtf file")?;
    let mut split = None;
    let mut spherical = false;
    let mut fold = 0;
    for arg in args {
        match arg.to_str() {
            Some("--spherical") if !spherical => spherical = true,
            Some(flag) if flag.starts_with("--scattered=") && split.is_none() => {
                fold = flag["--scattered=".len()..].parse::<usize>()?;
                if fold >= 5 {
                    return Err("expected --scattered=0..4".into());
                }
                split = Some("--scattered".to_owned());
            }
            Some(
                flag @ ("--within-odd" | "--within-even" | "--elevation" | "--elevation-even"
                | "--scattered"),
            ) if split.is_none() => split = Some(flag.to_owned()),
            _ => {
                return Err(
                    "usage: hrtf_holdout FILE [--elevation|--elevation-even|--within-odd|--within-even|--scattered[=0..4]] [--spherical]"
                        .into(),
                );
            }
        }
    }
    let original = CompiledHrtf::load(path)?.bank;
    let rate = original.sample_rate();
    let mut order: Vec<_> = original
        .measurements()
        .enumerate()
        .map(|(i, ([x, y, z], _))| {
            (
                y.atan2(x.hypot(z)),
                x.atan2(-z).rem_euclid(std::f32::consts::TAU),
                i,
            )
        })
        .collect();
    order.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut held = vec![false; order.len()];
    let mut excluded = vec![false; order.len()];
    if split.as_deref() == Some("--scattered") {
        // A reproducible 20% split independent of coordinate convention.
        order.sort_unstable_by_key(|p| (p.2 as u32).wrapping_mul(0x9e37_79b9));
        for &(_, _, i) in &order[fold * order.len() / 5..(fold + 1) * order.len() / 5] {
            held[i] = true;
        }
    } else {
        let mut remaining = order.as_mut_slice();
        let mut rings = Vec::new();
        while let Some(&(elevation, ..)) = remaining.first() {
            let count = remaining.partition_point(|p| p.0 - elevation <= 1e-5);
            let (ring, rest) = remaining.split_at_mut(count);
            remaining = rest;
            rings.push(ring);
        }
        let total = rings.len();
        for (ring_index, ring) in rings.into_iter().enumerate() {
            if let Some(flag) = split.as_deref() {
                let (skip, test) = ring_selection(flag, ring_index, total);
                for &(_, _, i) in ring.iter() {
                    excluded[i] = skip;
                    held[i] = test;
                }
            } else if ring.len() >= 6 {
                ring.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
                for &(_, _, i) in ring.iter().skip(1).step_by(2) {
                    held[i] = true;
                }
            }
        }
    }
    if !held.contains(&true) {
        return Err("no measurements selected for this split".into());
    }
    let stereo: Vec<(Vec<f32>, Vec<f32>)> = original
        .measurements()
        .map(|(_, ir)| ir.iter().map(|&[l, r]| (l, r)).unzip())
        .collect();
    let training: Vec<_> = original
        .measurements()
        .enumerate()
        .filter(|(i, _)| !held[*i] && !excluded[*i])
        .map(|(i, (direction, _))| HrirDirection {
            direction,
            left: &stereo[i].0,
            right: &stereo[i].1,
        })
        .collect();
    let mut bank = HrirBank::new(rate, &training)?;
    let label = if spherical {
        bank.enable_spherical_interpolation()?;
        "spherical"
    } else {
        bank.enable_bilinear_interpolation()?;
        "bilinear"
    };
    let mode = BinauralMode::Hrir(bank);
    let BinauralMode::Hrir(grid) = &mode else {
        unreachable!()
    };
    let mut out = BufWriter::new(std::io::stdout().lock());
    for (row, (direction, reference)) in original.measurements().enumerate() {
        if held[row] {
            let mut predicted = [[0.; 2]; MAX_HRIR_TAPS];
            let len = mode.add_response(rate, direction, 1., &mut predicted);
            let result = json!({
                "row": row, "rate": rate, "reference": reference,
                "nearest": grid.nearest(direction), (label): &predicted[..len]
            });
            writeln!(out, "{result}")?;
        }
    }
    out.flush()?;
    Ok(())
}

// Ring numbers are zero-based. Never extrapolate beyond the training rings.
fn ring_selection(flag: &str, index: usize, total: usize) -> (bool, bool) {
    let interior = index > 0 && index + 1 < total;
    match flag {
        "--within-odd" => (
            index.is_multiple_of(2) || !interior,
            index % 4 == 3 && index + 3 < total,
        ),
        "--within-even" => (
            !index.is_multiple_of(2),
            index % 4 == 2 && index + 2 < total,
        ),
        "--elevation-even" => (false, interior && index.is_multiple_of(2)),
        "--elevation" => (false, interior && !index.is_multiple_of(2)),
        _ => unreachable!("validated ring split"),
    }
}

#[test]
fn complementary_splits_keep_support_on_both_sides() {
    for total in 3..=24 {
        for flag in [
            "--within-odd",
            "--within-even",
            "--elevation",
            "--elevation-even",
        ] {
            let train = |j| ring_selection(flag, j, total) == (false, false);
            for i in 0..total {
                let (excluded, held) = ring_selection(flag, i, total);
                if held {
                    assert!(!excluded);
                    let step = if flag.starts_with("--within") { 2 } else { 1 };
                    assert!(i >= step && i + step < total);
                    assert!(train(i - step) && train(i + step));
                }
            }
        }
        for i in 1..total - 1 {
            assert_ne!(
                ring_selection("--elevation", i, total).1,
                ring_selection("--elevation-even", i, total).1
            );
        }
    }
}
