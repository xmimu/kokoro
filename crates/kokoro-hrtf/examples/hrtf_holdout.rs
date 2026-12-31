//! Withhold alternating azimuths or entire interior elevation rings.
//! Pipe the resulting JSON lines to tools/hrtf/metrics.py for a paired comparison.
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::{BinauralMode, HrirBank, HrirDirection, MAX_HRIR_TAPS};
use serde_json::json;
use std::io::{BufWriter, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected a .khrtf file")?;
    let vertical = match args.next() {
        None => false,
        Some(arg) if arg == "--elevation" && args.next().is_none() => true,
        _ => return Err("usage: hrtf_holdout FILE [--elevation]".into()),
    };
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
    let mut remaining = order.as_mut_slice();
    let mut ring_index = 0;
    while let Some(&(elevation, ..)) = remaining.first() {
        let count = remaining.partition_point(|p| p.0 - elevation <= 1e-5);
        let (ring, rest) = remaining.split_at_mut(count);
        remaining = rest;
        if vertical {
            if ring_index % 2 == 1 && !remaining.is_empty() {
                for &(_, _, i) in ring.iter() {
                    held[i] = true;
                }
            }
        } else if count >= 6 {
            ring.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
            for &(_, _, i) in ring.iter().skip(1).step_by(2) {
                held[i] = true;
            }
        }
        ring_index += 1;
    }
    if !held.contains(&true) {
        return Err("need an interior elevation ring or at least six azimuths".into());
    }
    let stereo: Vec<(Vec<f32>, Vec<f32>)> = original
        .measurements()
        .map(|(_, ir)| ir.iter().map(|&[l, r]| (l, r)).unzip())
        .collect();
    let training: Vec<_> = original
        .measurements()
        .enumerate()
        .filter(|(i, _)| !held[*i])
        .map(|(i, (direction, _))| HrirDirection {
            direction,
            left: &stereo[i].0,
            right: &stereo[i].1,
        })
        .collect();
    let mut bank = HrirBank::new(rate, &training)?;
    bank.enable_bilinear_interpolation()?;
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
                "nearest": grid.nearest(direction), "bilinear": &predicted[..len]
            });
            writeln!(out, "{result}")?;
        }
    }
    out.flush()?;
    Ok(())
}
