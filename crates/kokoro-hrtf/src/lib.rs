//! Load a versioned `.khrtf` file on the control thread. Use the offline
//! `tools/hrtf/compile_sofa.py` converter to prepare the file at the engine rate.
//! The renderer only needs the resulting [`HrirBank`].

#![forbid(unsafe_code)]

use kokoro_spatial::{HrirBank, HrirDirection, MAX_HRIR_DIRECTIONS, MAX_HRIR_TAPS};
use serde::Deserialize;
use std::io::{self, ErrorKind, Read};
use std::path::Path;

const HEADER_BYTES: usize = 20;
const MAX_METADATA: usize = 16 * 1024;
/// Largest valid v1 file, including metadata and checksum.
pub const MAX_BYTES: usize =
    HEADER_BYTES + MAX_METADATA + MAX_HRIR_DIRECTIONS * (3 + 2 * MAX_HRIR_TAPS) * 4 + 4;

/// Provenance and processing applied by the offline compiler.
#[derive(Debug, Deserialize)]
pub struct Metadata {
    /// Dataset and subject, or the input filename if unspecified.
    pub source: String,
    /// Original license notice. The host must check redistribution rights.
    pub license: String,
    /// Input sample rate in Hz.
    pub source_rate: u32,
    /// Compiled sample rate in Hz.
    pub sample_rate: u32,
    /// Common filter delay in output frames, already baked into every ear.
    pub filter_delay_frames: u32,
    /// Linear scale applied uniformly across directions and ears.
    pub gain: f64,
    /// Worst discarded energy fraction over all individual ears and directions.
    pub max_tail_energy_fraction: f64,
}

/// A validated bank ready for `BinauralMode::Hrir` and its offline metadata.
#[derive(Debug)]
pub struct CompiledHrtf {
    pub metadata: Metadata,
    pub bank: HrirBank,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

impl CompiledHrtf {
    /// Load a file with a bounded read, even if its header or length is corrupt.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Self::from_bytes(&bytes)
    }

    /// Decode a complete v1 file. No host state changes on failure.
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        if !(HEADER_BYTES + 4..=MAX_BYTES).contains(&bytes.len()) {
            return Err(invalid("invalid KHRF size"));
        }
        let (payload, crc) = bytes.split_at(bytes.len() - 4);
        let (header, body) = payload.split_at(HEADER_BYTES);
        if &header[..4] != b"KHRF" || header[4..8] != [1, 0, 0, 0] {
            return Err(invalid("unknown KHRF signature, version or flags"));
        }
        let word = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as usize;
        let (count, taps, metadata_len) = (word(8), word(12), word(16));
        if !(1..=MAX_HRIR_DIRECTIONS).contains(&count)
            || !(1..=MAX_HRIR_TAPS).contains(&taps)
            || metadata_len > MAX_METADATA
        {
            return Err(invalid("KHRF dimensions or metadata out of range"));
        }
        // Bounds above make all subsequent size arithmetic fit even on 32-bit hosts.
        let stride = 3 + 2 * taps;
        if body.len() != metadata_len + count * stride * 4 {
            return Err(invalid("wrong KHRF payload length"));
        }
        if crc32fast::hash(payload).to_le_bytes() != crc {
            return Err(invalid("KHRF checksum mismatch"));
        }
        let (json, records) = body.split_at(metadata_len);
        let metadata: Metadata = serde_json::from_slice(json)
            .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
        if metadata.source.trim().is_empty()
            || metadata.license.trim().is_empty()
            || metadata.source_rate == 0
            || metadata.sample_rate == 0
            || metadata.filter_delay_frames as usize >= taps
            || !metadata.gain.is_finite()
            || metadata.gain <= 0.
            || !(0.0..1.0).contains(&metadata.max_tail_energy_fraction)
        {
            return Err(invalid("invalid KHRF processing metadata"));
        }

        let samples: Vec<_> = records
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| f32::from_le_bytes(b))
            .collect();
        let measurements: Vec<_> = samples
            .chunks_exact(stride)
            .map(|row| HrirDirection {
                direction: [row[0], row[1], row[2]],
                left: &row[3..3 + taps],
                right: &row[3 + taps..],
            })
            .collect();
        let bank = HrirBank::new(metadata.sample_rate, &measurements).map_err(invalid)?;
        Ok(Self { metadata, bank })
    }
}

/// Attribution to include with products shipping the embedded measurements.
#[cfg(feature = "builtin-hrtf")]
pub const KEMAR_NOTICE: &str = include_str!("../THIRD_PARTY_NOTICES.txt");

/// Prepare the headphone mode on the control thread. Other rates use synthetic
/// binaural rendering. Invalid embedded data never triggers a silent fallback.
#[cfg(feature = "builtin-hrtf")]
pub fn builtin_mode(rate: u32) -> io::Result<kokoro_spatial::BinauralMode> {
    use kokoro_spatial::BinauralMode;
    let bytes: &[u8] = match rate {
        44100 => include_bytes!("../assets/kemar-44100.khrtf"),
        48000 => include_bytes!("../assets/kemar-48000.khrtf"),
        _ => return Ok(BinauralMode::Parametric),
    };
    let mut bank = CompiledHrtf::from_bytes(bytes)?.bank;
    if bank.sample_rate() != rate {
        return Err(invalid("embedded KEMAR rate mismatch"));
    }
    bank.enable_bilinear_interpolation().map_err(invalid)?;
    Ok(BinauralMode::Hrir(bank))
}

#[cfg(all(test, feature = "builtin-hrtf"))]
#[test]
fn embedded_rates_and_fallback() {
    use kokoro_spatial::BinauralMode;
    for rate in [44100, 48000] {
        let BinauralMode::Hrir(bank) = builtin_mode(rate).unwrap() else {
            panic!()
        };
        assert_eq!(
            (bank.sample_rate(), bank.directions(), bank.max_taps()),
            (rate, 710, 256)
        );
    }
    assert!(matches!(
        builtin_mode(96000).unwrap(),
        BinauralMode::Parametric
    ));
}
