use super::*;
pub use kokoro_dsp::ProgrammeMeter as KokoroProgrammeMeter;

/// Offline only. `pcm` must point to sample_count readable f32 samples, and
/// `out` must point to a writable non-overlapping result. No engine required.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_analyze_programme(
    pcm: *const f32,
    sample_count: usize,
    sample_rate: u32,
    channels: u16,
    out: *mut KokoroProgrammeMeter,
) -> i32 {
    guard(|| {
        if pcm.is_null() || out.is_null() {
            return KOKORO_ERR_NULL;
        }
        if sample_count > isize::MAX as usize / size_of::<f32>()
            || !pcm.is_aligned()
            || !out.is_aligned()
        {
            return KOKORO_ERR_INVALID;
        }
        let input = unsafe { std::slice::from_raw_parts(pcm, sample_count) };
        let Some(levels) = kokoro_dsp::analyze_programme(input, sample_rate, channels) else {
            return KOKORO_ERR_INVALID;
        };
        unsafe { out.write(levels) };
        KOKORO_OK
    })
}

#[test]
fn offline_programme_abi() {
    let mut out = std::mem::MaybeUninit::uninit();
    let pcm = [1., 1.];
    unsafe {
        assert_eq!(
            kokoro_analyze_programme(ptr::null(), 0, 48000, 1, out.as_mut_ptr()),
            KOKORO_ERR_NULL
        );
        assert_eq!(
            kokoro_analyze_programme(pcm.as_ptr(), 1, 48000, 2, out.as_mut_ptr()),
            KOKORO_ERR_INVALID
        );
        assert_eq!(
            kokoro_analyze_programme(pcm.as_ptr(), usize::MAX, 48000, 1, out.as_mut_ptr()),
            KOKORO_ERR_INVALID
        );
        assert_eq!(
            kokoro_analyze_programme(pcm.as_ptr(), 2, 48000, 1, out.as_mut_ptr()),
            KOKORO_OK
        );
        let result = out.assume_init();
        assert_eq!(result.windows, 0);
        assert!(result.true_peak > 1.2);
    }
}
