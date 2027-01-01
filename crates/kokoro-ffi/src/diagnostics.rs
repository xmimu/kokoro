//! Host-only pumping. A callback never crosses into the render graph.
use super::*;
use kokoro_engine::{LOG_TEXT_BYTES, LogFilter, LogRecord, TraceStats};
use std::{ffi::c_void, sync::Mutex};

#[repr(C)]
pub struct KokoroLogRecord {
    pub session_id: u64,
    pub elapsed_ms: u64,
    pub count: u64,
    pub code: u32,
    pub level: u32,
    pub category: u32,
    pub clip: u32,
    pub summary: u32,
    pub resource: [u8; LOG_TEXT_BYTES + 1],
    pub field: [u8; LOG_TEXT_BYTES + 1],
    pub message: [u8; LOG_TEXT_BYTES + 1],
}

fn copy_text(text: &str) -> [u8; LOG_TEXT_BYTES + 1] {
    let mut out = [0; LOG_TEXT_BYTES + 1];
    for (dst, &src) in out.iter_mut().zip(text.as_bytes()) {
        *dst = if src == 0 { b'?' } else { src };
    }
    out
}

impl From<LogRecord> for KokoroLogRecord {
    fn from(row: LogRecord) -> Self {
        Self {
            session_id: row.session_id,
            elapsed_ms: row.elapsed_ms,
            count: row.count,
            code: row.code as u32,
            level: row.code.level() as u32,
            category: row.code.category() as u32,
            clip: row.clip.unwrap_or(u32::MAX),
            summary: u32::from(row.summary),
            resource: copy_text(&row.resource),
            field: copy_text(&row.field),
            message: copy_text(&row.message),
        }
    }
}

#[repr(C)]
pub struct KokoroTraceStats {
    pub pending: u64,
    pub dropped: u64,
    pub dropped_details: u64,
    pub capacity: u64,
    pub detail_capacity: u64,
}

impl From<TraceStats> for KokoroTraceStats {
    fn from(s: TraceStats) -> Self {
        Self {
            pending: s.pending as u64,
            dropped: s.dropped,
            dropped_details: s.dropped_details,
            capacity: s.capacity as u64,
            detail_capacity: s.detail_capacity as u64,
        }
    }
}

pub type KokoroLogCallback = unsafe extern "C" fn(*mut c_void, *const KokoroLogRecord, u32);

#[derive(Default)]
pub(super) struct Callback {
    // Lock only during registration and snapshotting, never during host code.
    target: Mutex<Option<(KokoroLogCallback, usize)>>,
    active: AtomicBool,
}

fn with_engine(ptr: *mut KokoroEngine, f: impl FnOnce(&KokoroEngine) -> i32) -> i32 {
    guard(|| match unsafe { engine_ref(ptr) } {
        Some(engine) => f(engine),
        None => KOKORO_ERR_NULL,
    })
}

fn validate_output<T>(out: *mut T, count: u32) -> Result<(), i32> {
    if count == 0 {
        return Ok(());
    }
    if out.is_null() {
        return Err(KOKORO_ERR_NULL);
    }
    if !out.is_aligned() || count > i32::MAX as u32 || !valid_slice_len::<T>(count as usize) {
        return Err(KOKORO_ERR_INVALID);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_log_filter(
    engine: *mut KokoroEngine,
    level: u32,
    categories: u32,
) -> i32 {
    with_engine(engine, |e| {
        let Some(filter) = LogFilter::new(level, categories) else {
            return KOKORO_ERR_INVALID;
        };
        e.control.set_log_filter(filter);
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_flush_logs(engine: *mut KokoroEngine) -> i32 {
    with_engine(engine, |e| {
        e.control.flush_logs();
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_read_logs(
    engine: *mut KokoroEngine,
    out: *mut KokoroLogRecord,
    capacity: u32,
) -> i32 {
    with_engine(engine, |e| {
        ffi_try!(validate_output(out, capacity));
        let rows = e.control.read_logs(capacity as usize);
        let n = rows.len();
        for (i, row) in rows.into_iter().enumerate() {
            unsafe { out.add(i).write(row.into()) };
        }
        n as i32
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_set_log_callback(
    engine: *mut KokoroEngine,
    callback: Option<KokoroLogCallback>,
    context: *mut c_void,
) -> i32 {
    with_engine(engine, |e| {
        let mut target = e.logs.target.lock().unwrap_or_else(|e| e.into_inner());
        if e.logs.active.load(Ordering::Acquire) {
            return KOKORO_ERR_BUSY;
        }
        *target = callback.map(|cb| (cb, context.expose_provenance()));
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_process_logs(engine: *mut KokoroEngine, budget: u32) -> i32 {
    with_engine(engine, |e| {
        let (callback, context) = {
            let target = e.logs.target.lock().unwrap_or_else(|e| e.into_inner());
            let Some(target) = *target else {
                return 0;
            };
            if e.logs.active.swap(true, Ordering::AcqRel) {
                return KOKORO_ERR_BUSY;
            }
            target
        };
        let _active = RenderGuard(&e.logs.active);
        let batch: Vec<KokoroLogRecord> = e
            .control
            .read_logs(budget as usize)
            .into_iter()
            .map(Into::into)
            .collect();
        if !batch.is_empty() {
            // Registration cannot change until the guard is dropped. The caller
            // guarantees context lifetime, thread affinity and no unwind.
            unsafe {
                callback(
                    ptr::with_exposed_provenance_mut(context),
                    batch.as_ptr(),
                    batch.len() as u32,
                )
            };
        }
        batch.len() as i32
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_subscribe_trace(
    engine: *mut KokoroEngine,
    capacity: u32,
    id: *mut u64,
) -> i32 {
    with_engine(engine, |e| {
        ffi_try!(validate_output(id, 1));
        if capacity == 0 || capacity as usize > kokoro_engine::MAX_TRACE_CAPACITY {
            return KOKORO_ERR_INVALID;
        }
        let value = ffi_try!(
            e.control
                .subscribe_trace(capacity as usize)
                .map_err(map_audio_error)
        );
        unsafe { id.write(value) };
        KOKORO_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_unsubscribe_trace(
    engine: *mut KokoroEngine,
    id: u64,
) -> i32 {
    with_engine(engine, |e| {
        if e.control.unsubscribe_trace(id) {
            KOKORO_OK
        } else {
            KOKORO_ERR_INVALID
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_dispatch_traces(
    engine: *mut KokoroEngine,
    budget: u32,
) -> i32 {
    with_engine(engine, |e| {
        e.control
            .dispatch_traces(budget.min(i32::MAX as u32) as usize) as i32
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_read_trace(
    engine: *mut KokoroEngine,
    id: u64,
    out: *mut KokoroVoiceEvent,
    capacity: u32,
) -> i32 {
    with_engine(engine, |e| {
        ffi_try!(validate_output(out, capacity));
        let Some(rows) = e.control.read_trace(id, capacity as usize) else {
            return KOKORO_ERR_INVALID;
        };
        let n = rows.len();
        for (i, row) in rows.into_iter().enumerate() {
            unsafe { out.add(i).write(row.into()) };
        }
        n as i32
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kokoro_engine_trace_stats(
    engine: *mut KokoroEngine,
    id: u64,
    out: *mut KokoroTraceStats,
) -> i32 {
    with_engine(engine, |e| {
        ffi_try!(validate_output(out, 1));
        let Some(s) = e.control.trace_stats(id) else {
            return KOKORO_ERR_INVALID;
        };
        unsafe { out.write(s.into()) };
        KOKORO_OK
    })
}
