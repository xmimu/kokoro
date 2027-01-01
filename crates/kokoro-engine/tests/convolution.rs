use kokoro_dsp::CONVOLUTION_LATENCY as P;
use kokoro_engine::{ClipDefinition, EngineConfig, EventDefinition, PlayOptions, create_engine};
use kokoro_types::{AudioBuffer, AudioConfig, BusId};

#[test]
fn impulse_compensation_matches_bypass_and_keeps_last_sample() {
    for block in [1, 17, 256, 769] {
        let (c, mut r) = create_engine(
            EngineConfig::new(AudioConfig {
                channels: 1,
                max_block_size: block,
                ..Default::default()
            })
            .with_max_voices(2),
        )
        .unwrap();
        let wet = c.create_bus("room", None).unwrap();
        let mut ir = vec![0.; P + 21];
        ir[0] = 0.5;
        *ir.last_mut().unwrap() = -0.25;
        c.set_bus_latency_compensation(BusId::MASTER, P - 1)
            .unwrap();
        assert!(c.add_convolution_reverb(wet, &ir, 1, 48000).is_err());
        c.set_bus_latency_compensation(BusId::MASTER, P).unwrap();
        assert!(c.add_convolution_reverb(wet, &ir, 1, 44100).is_err());
        let slot = c.add_convolution_reverb(wet, &ir, 1, 48000).unwrap();
        assert_eq!(slot, 0);
        ir.fill(0.);
        let id = c
            .register_asset_buffer(None, AudioBuffer::from_planar(1, 1, vec![0.25]), 48000)
            .unwrap();
        c.register_event(
            EventDefinition::new("tick", BusId::MASTER)
                .with_clip(ClipDefinition::new(c.asset(id).unwrap())),
        )
        .unwrap();
        for bypass in [false, true, false] {
            c.set_bus_effect_bypass(wet, slot, bypass, 0.).unwrap();
            c.play_event("tick").unwrap();
            c.play_event_with("tick", PlayOptions::new().on_bus(wet))
                .unwrap();
            let mut x = vec![0.; 2 * P + 57];
            r.render_interleaved(&mut x);
            for (i, &y) in x.iter().enumerate() {
                let wanted = if i == P {
                    if bypass { 0.5 } else { 0.375 }
                } else if !bypass && i == 2 * P + 20 {
                    -0.0625
                } else {
                    0.
                };
                assert!((y - wanted).abs() < 1e-6, "at {i}: {y}, expected {wanted}");
            }
        }
    }
}
