//! C-facing interleaved impulse responses. The input is only borrowed here.
use super::*;
use kokoro_dsp::MAX_CONVOLUTION_FRAMES;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_add_convolution_reverb(
    engine: *mut KokoroEngine,
    bus: u32,
    pcm: *const f32,
    sample_count: u32,
    channels: u16,
    sample_rate: u32,
    out_index: *mut u32,
) -> i32 {
    if pcm.is_null() || out_index.is_null() {
        return KOKORO_ERR_NULL;
    }
    let n = sample_count as usize;
    if !pcm.is_aligned()
        || !out_index.is_aligned()
        || !(1..=2).contains(&channels)
        || n == 0
        || n > MAX_CONVOLUTION_FRAMES * channels as usize
        || !n.is_multiple_of(channels as usize)
    {
        return KOKORO_ERR_INVALID;
    }
    submit(engine, |c| {
        let samples = unsafe { std::slice::from_raw_parts(pcm, n) };
        let index = c.add_convolution_reverb(BusId(bus), samples, channels, sample_rate)?;
        unsafe {
            *out_index = index as u32;
        }
        Ok(())
    })
}
