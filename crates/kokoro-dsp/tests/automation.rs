use kokoro_dsp::{AudioEffect, Biquad, Delay};
use kokoro_types::{AudioBuffer, AudioConfig};

#[test]
fn prepare_preserves_targets_set_before_insertion() {
    use kokoro_dsp::{Chorus, Gain, Pan, Reverb};
    let mut effects: Vec<(Box<dyn AudioEffect>, &str)> = vec![
        (Box::new(Gain::new(1.)), "gain"),
        (Box::new(Pan::new(0.)), "pan"),
        (Box::new(Chorus::new(1., 2., 5., 0.)), "mix"),
        (Box::new(Reverb::new(0.5, 0.5, 0.)), "wet"),
    ];
    for (mut effect, param) in effects.drain(..) {
        assert!(effect.set_param(param, 0.75));
        effect.prepare(&AudioConfig::stereo_44k());
        assert_eq!(effect.param_value(param), Some(0.75), "{}", effect.name());
    }
}

#[test]
fn filter_retargets_are_finite_and_independent_of_block_size() {
    fn run(block: usize) -> Vec<f32> {
        let mut filter = Biquad::low_pass(600., 0.7);
        filter.prepare(&AudioConfig::default());
        let mut result = Vec::new();
        for step in 0..32 {
            filter.set_frequency(if step % 2 == 0 { 20. } else { 20_000. });
            filter.set_q(if step % 3 == 0 { 20. } else { 0.1 });
            for offset in (0..127).step_by(block) {
                let frames = block.min(127 - offset);
                let mut audio = AudioBuffer::from_planar(2, frames, vec![0.25; 2 * frames]);
                filter.process(&mut audio, frames);
                assert_eq!(audio.channel(0), audio.channel(1));
                result.extend_from_slice(audio.channel(0));
            }
        }
        result
    }
    let reference = run(1);
    assert!(reference.iter().all(|s| s.is_finite() && s.abs() < 4.));
    assert_eq!(reference, run(64));
}

#[test]
fn delay_smooths_wet_changes_and_invalidates_old_samples_on_reset() {
    let mut delay = Delay::new(1., 0., 0.);
    delay.prepare(&AudioConfig::default());
    delay.set_mix(1.);
    delay.set_delay_ms(20.);
    let mut signal = AudioBuffer::from_planar(1, 512, vec![1.; 512]);
    delay.process(&mut signal, 512);
    assert!(signal.channel(0)[0] > 0.99);
    assert_eq!(signal.channel(0)[300], 0.);
    delay.reset();
    let mut zero = AudioBuffer::new(1, 2048);
    delay.process(&mut zero, 2048);
    assert_eq!(zero.peak_prefix(2048), 0.);
}
