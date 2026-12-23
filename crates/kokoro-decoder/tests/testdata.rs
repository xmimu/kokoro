use std::path::PathBuf;

use kokoro_decoder::decode_file;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name)
}

#[test]
fn decodes_wav_fixture() {
    let audio = decode_file(testdata("tone_440_1s.wav")).unwrap();
    assert_eq!(audio.sample_rate, 44_100);
    assert_eq!(audio.buffer.channels(), 1);
    assert_eq!(audio.frames(), 44_100);
    assert!(audio.buffer.peak() > 0.4);
}

#[test]
fn decodes_ogg_fixture() {
    let audio = decode_file(testdata("tone_440_1s.ogg")).unwrap();
    assert_eq!(audio.sample_rate, 48_000);
    assert_eq!(audio.buffer.channels(), 2);
    assert_eq!(audio.frames(), 48_000);
    assert!(audio.buffer.peak() > 0.3);
}

#[test]
fn decodes_flac_fixture() {
    let audio = decode_file(testdata("tone_440_1s.flac")).unwrap();
    assert_eq!(audio.sample_rate, 44_100);
    assert_eq!(audio.buffer.channels(), 1);
    assert_eq!(audio.frames(), 44_100);
    assert!(audio.buffer.peak() > 0.4);
}

#[test]
fn decodes_stereo_fixture() {
    let audio = decode_file(testdata("stereo_tone.wav")).unwrap();
    assert_eq!(audio.sample_rate, 48_000);
    assert_eq!(audio.buffer.channels(), 2);
    assert_eq!(audio.frames(), 24_000);
    assert!(audio.buffer.peak() > 0.3);
    assert_ne!(audio.buffer.channel(0)[100], audio.buffer.channel(1)[100]);
}
