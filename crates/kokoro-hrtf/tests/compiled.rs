use kokoro_engine::{ClipDefinition, EngineConfig, EventDefinition, PlayOptions, create_engine};
use kokoro_hrtf::CompiledHrtf;
use kokoro_spatial::BinauralMode;
use kokoro_types::{AudioBuffer, BusId};

// Rebuilt and compared byte-for-byte by tools/hrtf/test_compile_sofa.py.
const FIXTURE: &[u8] = include_bytes!("impulses.khrtf");

fn resign(data: &mut [u8]) {
    let (body, crc) = data.split_at_mut(data.len() - 4);
    crc.copy_from_slice(&crc32fast::hash(body).to_le_bytes());
}

#[test]
fn imports_axes_ear_order_and_per_measurement_delay() {
    let CompiledHrtf { metadata, bank } = CompiledHrtf::from_bytes(FIXTURE).unwrap();
    assert_eq!(metadata.source, "Kokoro synthetic");
    assert_eq!(metadata.license, "MIT");
    assert_eq!(metadata.filter_delay_frames, 0);
    assert_eq!(bank.sample_rate(), 48_000);
    assert_eq!((bank.directions(), bank.max_taps()), (3, 5));
    let directions: Vec<_> = bank.measurements().map(|(d, _)| d).collect();
    assert_eq!(directions, [[1., 0., 0.], [0., 0., -1.], [0., 1., 0.]]);
    assert_eq!(bank.nearest([0., 0., -1.])[1], [0.5, 0.5]);
    assert_eq!(bank.nearest([0., 1., 0.])[0], [0.375, 0.125]);
    assert_eq!(
        bank.nearest([1., 0., 0.]),
        &[[0., 0.75], [0., -0.25], [0.25, 0.], [0., 0.], [0., 0.]]
    );
}

#[test]
fn rejects_truncation_extra_bytes_and_accidental_corruption() {
    for len in 0..FIXTURE.len() {
        assert!(CompiledHrtf::from_bytes(&FIXTURE[..len]).is_err());
    }
    let mut bytes = FIXTURE.to_vec();
    bytes.push(0);
    assert!(CompiledHrtf::from_bytes(&bytes).is_err());
    for index in 0..FIXTURE.len() {
        let mut bytes = FIXTURE.to_vec();
        bytes[index] ^= 1;
        assert!(CompiledHrtf::from_bytes(&bytes).is_err());
    }
}

#[test]
fn enforces_limits_and_runtime_invariants_even_with_valid_checksum() {
    let offset = 20 + u32::from_le_bytes(FIXTURE[16..20].try_into().unwrap()) as usize;
    let mut bytes = FIXTURE.to_vec();
    for (start, replacement) in [
        (4, 2_u32.to_le_bytes()),
        (8, u32::MAX.to_le_bytes()),
        (12, 257_u32.to_le_bytes()),
        (16, u32::MAX.to_le_bytes()),
        (20, [0xff; 4]),
        (offset, f32::NAN.to_le_bytes()),
        (offset + 12, f32::INFINITY.to_le_bytes()),
        (offset + 12, 17_f32.to_le_bytes()),
    ] {
        bytes.copy_from_slice(FIXTURE);
        bytes[start..start + 4].copy_from_slice(&replacement);
        resign(&mut bytes);
        assert!(CompiledHrtf::from_bytes(&bytes).is_err());
    }
    bytes.copy_from_slice(FIXTURE);
    bytes.copy_within(offset..offset + 12, offset + 13 * 4);
    resign(&mut bytes);
    assert!(CompiledHrtf::from_bytes(&bytes).is_err());
}

#[test]
fn mismatched_replacement_keeps_the_active_impulse_response() {
    let (control, mut renderer) =
        create_engine(EngineConfig::default().with_max_voices(1)).unwrap();
    let loaded =
        CompiledHrtf::load(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/impulses.khrtf")).unwrap();
    control
        .set_binaural(BinauralMode::Hrir(loaded.bank))
        .unwrap();
    renderer.render_interleaved(&mut [0.; 2]);
    let mut wrong_rate = FIXTURE.to_vec();
    let pos = wrong_rate.windows(5).position(|w| w == b"48000").unwrap();
    wrong_rate[pos..pos + 5].copy_from_slice(b"44100");
    resign(&mut wrong_rate);
    let replacement = CompiledHrtf::from_bytes(&wrong_rate).unwrap();
    assert!(
        control
            .set_binaural(BinauralMode::Hrir(replacement.bank))
            .is_err()
    );

    let id = control
        .register_asset_buffer(None, AudioBuffer::from_planar(1, 1, vec![1.]), 48_000)
        .unwrap();
    control
        .register_event(
            EventDefinition::new("tap", BusId::MASTER)
                .with_clip(ClipDefinition::new(control.asset(id).unwrap()))
                .with_fades(0., 0.),
        )
        .unwrap();
    control
        .play_event_with("tap", PlayOptions::new().at_position([1., 0., 0.]))
        .unwrap();
    let mut frames = [[0.; 2]; 8];
    renderer.render_interleaved(frames.as_flattened_mut());
    assert_eq!(frames[..3], [[0., 0.75], [0., -0.25], [0.25, 0.]]);
    assert_eq!(frames[3..], [[0.; 2]; 5]);
}
