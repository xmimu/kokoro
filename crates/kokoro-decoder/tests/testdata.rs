use std::path::PathBuf;

use kokoro_decoder::{StreamDecoder, StreamSource, decode_file};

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

#[test]
fn seeking_matches_continuous_conversion_across_packet_and_rate_boundaries() {
    for name in ["tone_440_1s.wav", "tone_440_1s.flac", "tone_440_1s.ogg"] {
        for rate in [24000, 44100, 48000] {
            let source = StreamSource::File(testdata(name));
            let mut decoder = StreamDecoder::open(&source, rate).unwrap();
            let expected = decode_file(testdata(name))
                .unwrap()
                .resampled(rate)
                .unwrap();
            for target in [rate as usize - 47, 8000, 0, 5123, 13000, 17] {
                decoder
                    .seek_to_frame(target as u64)
                    .unwrap_or_else(|err| panic!("{name} {rate} frame {target}: {err}"));
                let mut start = target;
                for n in [1, 23, 127] {
                    let Some(chunk) = decoder.read_chunk(n).unwrap() else {
                        break;
                    };
                    let end = start + chunk.frames;
                    assert!(
                        chunk
                            .channel(0)
                            .iter()
                            .zip(&expected.buffer.channel(0)[start..end])
                            .all(|(x, y)| (x - y).abs() < 1e-5),
                        "{name} {rate} {target}"
                    );
                    start = end;
                }
                assert_eq!(start, (target + 151).min(expected.frames()));
            }
        }
    }
}
