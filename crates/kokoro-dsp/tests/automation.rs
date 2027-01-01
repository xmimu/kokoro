use kokoro_dsp::{AudioEffect, Biquad, Delay};
use kokoro_types::{AudioBuffer, AudioConfig};

#[test]
fn automation_preserves_limiter_ceiling_and_smooths_compression() {
    use kokoro_dsp::{Compressor, Gain, Limiter};
    let mut input = AudioBuffer::from_planar(1, 512, vec![1.; 512]);
    let mut gain = Gain::new(1.);
    gain.set_gain(f32::NAN);
    gain.process(&mut input, 512);
    assert_eq!(input.peak(), 1.);
    gain.set_gain(5.);
    assert_eq!(gain.param_value("gain"), Some(4.));
    let mut compressor = Compressor::new(0., 1., 0.1, 50.);
    compressor.prepare(&AudioConfig::stereo_48k());
    compressor.set_threshold_db(-40.);
    compressor.set_ratio(16.);
    compressor.set_knee_db(6.);
    compressor.process(&mut input, 512);
    assert!(input.sample(0, 0) > 0.99);
    assert!(input.sample(0, 511) < 0.1);
    let mut limiter = Limiter::new(1.);
    limiter.set_release_ms(2500.);
    assert_eq!(limiter.param_value("release_ms"), Some(2000.));
    limiter.set_threshold(0.2);
    input.samples_mut().fill(1.);
    limiter.process(&mut input, 512);
    assert!(input.peak() <= 0.200001);
    limiter.set_threshold(1.);
    input.samples_mut().fill(1.);
    limiter.process(&mut input, 512);
    assert!(input.sample(0, 0) < 0.21 && input.sample(0, 239) == 1.);
}

#[test]
fn reverb_smooths_width_without_losing_snapshot_targets() {
    let mut effect = kokoro_dsp::Reverb::new(0.7, 0.5, 1.).with_dry(0.);
    effect.prepare(&AudioConfig::stereo_48k());
    let mut impulse = AudioBuffer::new(2, 1215);
    *impulse.sample_mut(0, 0) = 1.;
    effect.process(&mut impulse, 1215);
    effect.set_width(0.);
    assert_eq!(effect.param_value("width"), Some(0.));
    let mut tail = AudioBuffer::new(2, 2);
    effect.process(&mut tail, 2);
    assert!(tail.channel(0).iter().any(|&x| x.abs() > 0.001));
    assert!(tail.channel(1).iter().all(|&x| x.abs() < 0.001));
}

#[test]
fn effect_memory_includes_box_and_latency_saturates() {
    use kokoro_dsp::{Chorus, EffectChain, Reverb};
    let effects: Vec<Box<dyn AudioEffect>> = vec![
        Box::new(Delay::new(1., 0., 1.)),
        Box::new(Chorus::new(1., 2., 5., 0.)),
        Box::new(Reverb::new(0.5, 0.5, 1.)),
    ];
    for effect in effects {
        assert!(effect.resident_bytes() >= std::mem::size_of_val(&*effect));
    }
    struct Slow;
    impl AudioEffect for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn prepare(&mut self, _: &AudioConfig) {}
        fn process(&mut self, _: &mut AudioBuffer, _: usize) {}
        fn reset(&mut self) {}
        fn latency_frames(&self) -> usize {
            usize::MAX
        }
    }
    let mut chain = EffectChain::new(2);
    for _ in 0..2 {
        assert!(chain.push(Box::new(Slow)).is_ok());
    }
    assert_eq!(chain.latency_frames(), usize::MAX);
}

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
fn cancelled_filter_targets_preserve_the_existing_impulse_tail() {
    fn render(cancel: bool) -> Vec<f32> {
        let mut filter = Biquad::low_pass(200., 5.);
        filter.prepare(&AudioConfig::default());
        let mut impulse = AudioBuffer::from_planar(1, 1, vec![1.]);
        filter.process(&mut impulse, 1);
        if cancel {
            filter.set_frequency(8000.);
            filter.set_q(0.1);
            filter.set_frequency(200.);
            filter.set_q(5.);
        }
        let mut tail = AudioBuffer::new(1, 512);
        filter.process(&mut tail, 512);
        tail.samples().to_vec()
    }
    let expected = render(false);
    assert!(expected[300].abs() > 1e-4);
    assert_eq!(expected, render(true));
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

#[test]
fn filter_fade_uses_the_longer_request_and_zero_can_finish_it_without_resetting_history() {
    fn run(freq_ms: f32, q_ms: f32, update: Option<&str>) -> Vec<f32> {
        let mut filter = Biquad::low_pass(100., 0.707);
        filter.prepare(&AudioConfig::default());
        assert!(filter.set_param_smoothed("frequency", 2400., freq_ms));
        assert!(filter.set_param_smoothed("q", 2., q_ms));
        let mut pcm = vec![];
        for i in 0..3 {
            if i == 1
                && let Some(param) = update
            {
                assert!(filter.set_param_smoothed(param, filter.param_value(param).unwrap(), 0.));
            }
            let mut input = AudioBuffer::from_planar(1, 24, vec![1.; 24]);
            filter.process(&mut input, 24);
            pcm.extend_from_slice(input.channel(0));
        }
        pcm
    }
    let immediate = run(0., 0., None);
    let fade = run(1., 0., None);
    assert_ne!(fade[0], immediate[0]);
    assert_ne!(fade[24], immediate[24]);
    assert_eq!(fade[48..], immediate[48..]);
    assert_eq!(fade, run(0.5, 1., None));
    assert_eq!(run(1., 0., Some("frequency"))[24..], immediate[24..]);
    assert_eq!(run(1., 0., Some("q")), fade);
}
