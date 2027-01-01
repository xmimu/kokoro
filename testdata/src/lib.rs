//! Synthetic recordings and manifests shared by test and example targets.
//! Kept in a dev-dependency so tests also run from unpacked crates.

use std::path::{Path, PathBuf};

/// Resolve a file relative to this package, including in the Cargo registry.
pub fn path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

/// One second of 440 Hz mono audio at 44.1 kHz.
pub const TONE_WAV: &[u8] = include_bytes!("../tone_440_1s.wav");
/// Half a second of stereo audio at 48 kHz.
pub const STEREO_WAV: &[u8] = include_bytes!("../stereo_tone.wav");
/// Synthetic binaural impulses, checked byte for byte by tools/hrtf/test_compile_sofa.py.
pub const IMPULSES: &[u8] = include_bytes!("../impulses.khrtf");
/// Synthetic directions on a cube.
pub const CUBE: &[u8] = include_bytes!("../cube.khrtf");
/// Synthetic directions on a horizontal ring.
pub const RING: &[u8] = include_bytes!("../ring.khrtf");
