use kokoro_ffi::*;
use std::ptr;

#[test]
fn interleaved_ir_is_validated_and_copied_on_control_thread() {
    unsafe {
        let e = kokoro_engine_create(ptr::null());
        assert!(!e.is_null());
        let mut index = u32::MAX;
        let mut ir = [1., 0., 0., 1.];
        let add = |pcm, count, channels, rate, out| {
            kokoro_engine_add_convolution_reverb(e, 0, pcm, count, channels, rate, out)
        };
        assert_eq!(add(ptr::null(), 4, 2, 48000, &mut index), KOKORO_ERR_NULL);
        assert_eq!(
            add(ir.as_ptr(), 4, 2, 48000, ptr::null_mut()),
            KOKORO_ERR_NULL
        );
        for (n, ch, rate) in [
            (4, 0, 48000),
            (3, 2, 48000),
            (4, 2, 44100),
            (4, 3, 48000),
            (0, 2, 48000),
            (u32::MAX, 1, 48000),
        ] {
            assert_eq!(
                add(ir.as_ptr(), n, ch, rate, &mut index),
                KOKORO_ERR_INVALID
            );
        }
        assert_eq!(index, u32::MAX);
        assert_eq!(add(ir.as_ptr(), 4, 2, 48000, &mut index), KOKORO_OK);
        assert_eq!(index, 0);
        ir.fill(f32::NAN);
        assert_eq!(
            add(ir.as_ptr(), 4, 2, 48000, &mut index),
            KOKORO_ERR_INVALID
        );
        let mut pcm = [0.; 1024];
        assert_eq!(
            kokoro_engine_render_interleaved(e, pcm.as_mut_ptr(), 512),
            512
        );
        assert!(pcm.iter().all(|&x| x == 0.));
        kokoro_engine_destroy(e);
    }
}
