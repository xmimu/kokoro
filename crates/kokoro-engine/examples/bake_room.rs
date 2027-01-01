//! Bake a wet-only stereo IR. Output path alone uses the station booth.
//! Optional arguments: rate order sizeXYZ sourceXYZ earXYZ -X +X -Y +Y -Z +Z.
use kokoro_spatial::rooms::RoomBake;
use std::{env, error::Error, fs::File, io::BufWriter};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let path = args.next().ok_or("provide a new WAV path")?;
    let mut room = RoomBake {
        size: [6.2, 3.3, 6.],
        source: [3.1, 1.38, 3.1],
        ear: [3.1, 1.55, 4.],
        surfaces: [0.54, 0.6, 0.43, 0.38, 0.5, 0.48],
        order: 4,
        rate: 48000,
    };
    if let Some(rate) = args.next() {
        room.rate = rate.parse()?;
        room.order = args.next().ok_or("missing order")?.parse()?;
        for value in room
            .size
            .iter_mut()
            .chain(&mut room.source)
            .chain(&mut room.ear)
            .chain(&mut room.surfaces)
        {
            *value = args
                .next()
                .ok_or("expected 15 geometry and reflection values")?
                .parse()?;
        }
        if args.next().is_some() {
            return Err("unexpected trailing argument".into());
        }
    }
    let ir = room
        .bake()
        .ok_or("invalid room geometry, order, rate or response length")?;
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: room.rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wave = hound::WavWriter::new(BufWriter::new(File::create_new(path)?), spec)?;
    for &s in &ir {
        wave.write_sample(s)?;
    }
    wave.finalize()?;
    println!("{} frames at {} Hz", ir.len() / 2, room.rate);
    Ok(())
}
