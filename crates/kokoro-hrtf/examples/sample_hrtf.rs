//! Query a compiled bank offline. Each JSON line [x,y,z] in listener space
//! yields one JSON line of raw stereo taps [[left,right], ...] at the bank rate.
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::{BinauralMode, MAX_HRIR_TAPS};
use std::io::{BufRead, BufWriter, Write};

const USAGE: &str = "usage: sample_hrtf FILE [--bilinear]";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or(USAGE)?;
    let bilinear = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--bilinear" => true,
        _ => return Err(USAGE.into()),
    };
    let mut bank = CompiledHrtf::load(path)?.bank;
    if bilinear {
        bank.enable_bilinear_interpolation()?;
    }
    let rate = bank.sample_rate();
    let taps = bank.max_taps();
    let mode = BinauralMode::Hrir(bank);
    let mut out = BufWriter::new(std::io::stdout().lock());
    for (index, line) in std::io::stdin().lock().lines().enumerate() {
        let direction = serde_json::from_str(&line?)
            .ok()
            .and_then(unit_direction)
            .ok_or_else(|| format!("line {}: expected finite nonzero [x,y,z]", index + 1))?;
        let mut response = [[0.; 2]; MAX_HRIR_TAPS];
        mode.add_response(rate, direction, 1., &mut response);
        writeln!(out, "{}", serde_json::json!(&response[..taps]))?;
        out.flush()?;
    }
    Ok(())
}

fn unit_direction(v: [f32; 3]) -> Option<[f32; 3]> {
    // Match HrirBank's f32 normalization for directions from the source bank.
    let norm = |[x, y, z]: [f32; 3]| (x * x + y * y + z * z).sqrt();
    let length = norm(v);
    if length.is_finite() && length > 1e-6 {
        return Some(v.map(|x| x * length.recip()));
    }
    // Rescale extreme magnitudes before squaring to avoid overflow/underflow.
    let scale = v.map(f32::abs).into_iter().fold(0., f32::max);
    if scale == 0. || !v.into_iter().all(f32::is_finite) {
        return None;
    }
    let scaled = v.map(|x| x / scale);
    let length = norm(scaled);
    Some(scaled.map(|x| x / length))
}

#[test]
fn directions_must_be_finite_and_nonzero_at_any_scale() {
    assert_eq!(unit_direction([0.; 3]), None);
    assert_eq!(unit_direction([1., f32::NAN, 0.]), None);
    assert_eq!(unit_direction([0., 0., f32::INFINITY]), None);
    for length in [1., f32::MIN_POSITIVE, f32::MAX] {
        assert_eq!(unit_direction([0., 0., -length]), Some([0., 0., -1.]));
    }
}
