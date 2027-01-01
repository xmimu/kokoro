//! Host-side structured diagnostics. No global logger or callbacks. Render
//! threads only publish existing counters and copy-only playback notifications.
use super::*;
use std::time::{Duration, Instant};

const QUEUE_LIMIT: usize = 128;
const KEY_LIMIT: usize = 64;
const WINDOW: Duration = Duration::from_secs(1);
pub const LOG_TEXT_BYTES: usize = 192;

#[derive(Debug, Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u32)]
pub enum LogLevel {
    Off = 0,
    Error = 1,
    #[default]
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl LogLevel {
    pub fn from_code(level: u32) -> Option<Self> {
        Some(match level {
            0 => Self::Off,
            1 => Self::Error,
            2 => Self::Warn,
            3 => Self::Info,
            4 => Self::Debug,
            5 => Self::Trace,
            _ => return None,
        })
    }
}

/// Bit values for [LogFilter::categories].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum LogCategory {
    Engine = 1,
    Device = 2,
    Asset = 4,
    Bank = 8,
    Streaming = 16,
    Mixing = 32,
    Spatial = 64,
    Music = 128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogFilter {
    pub level: LogLevel,
    pub categories: u32,
}

impl Default for LogFilter {
    fn default() -> Self {
        Self {
            level: LogLevel::Warn,
            categories: Self::ALL,
        }
    }
}

impl LogFilter {
    pub const ALL: u32 = 255;
    pub fn new(level: u32, categories: u32) -> Option<Self> {
        let level = LogLevel::from_code(level)?;
        (categories & !Self::ALL == 0).then_some(Self { level, categories })
    }
    pub fn allows(self, code: LogCode) -> bool {
        self.level >= code.level() && self.categories & code.category() as u32 != 0
    }
}

macro_rules! codes {
    ($($name:ident = $number:literal, $level:ident, $category:ident;)+) => {
        /// Stable machine-readable codes shared by the Rust, C and Godot hosts.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(u32)]
        pub enum LogCode { $($name = $number,)+ }
        impl LogCode {
            pub fn level(self) -> LogLevel {
                match self { $(Self::$name => LogLevel::$level,)+ }
            }
            pub fn category(self) -> LogCategory {
                match self { $(Self::$name => LogCategory::$category,)+ }
            }
        }
    };
}
codes! {
    EngineStarted = 1001, Info, Engine;
    EngineStopped = 1002, Info, Engine;
    CommandQueueFull = 1003, Warn, Engine;
    TraceExportFailed = 1004, Warn, Engine;
    HostOperationFailed = 1005, Error, Engine;
    DeviceFailed = 2001, Error, Device;
    AssetLoadFailed = 3001, Error, Asset;
    AssetLoaded = 3002, Debug, Asset;
    BankInvalid = 4001, Error, Bank;
    BankCommitFailed = 4002, Error, Bank;
    BankPublished = 4003, Info, Bank;
    ConcurrencyTightened = 4004, Warn, Bank;
    StreamUnderrun = 5001, Warn, Streaming;
    StreamFailed = 5002, Error, Streaming;
    MixLayerChanged = 6001, Trace, Mixing;
    SpatialFallback = 7001, Warn, Spatial;
    MusicInvalid = 8001, Warn, Music;
    SelectorResolved = 1006, Trace, Engine;
    ParameterChanged = 1007, Trace, Engine;
}

/// A control-side record. Text fields are independently truncated at a UTF-8
/// boundary. Time is host elapsed time in this session, never a render frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub session_id: u64,
    pub elapsed_ms: u64,
    pub code: LogCode,
    pub resource: String,
    pub field: String,
    pub clip: Option<u32>,
    pub message: String,
    /// Occurrences represented by this row, excluding any previous report.
    pub count: u64,
    pub summary: bool,
}

impl std::fmt::Display for LogRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{:?} {:?} K{}] {:?}",
            self.code.level(),
            self.code.category(),
            self.code as u32,
            self.code
        )?;
        if !self.resource.is_empty() {
            write!(f, " {}", self.resource)?;
        }
        if let Some(i) = self.clip {
            write!(f, " clip[{i}]")?;
        }
        if !self.field.is_empty() {
            write!(f, " {}", self.field)?;
        }
        if !self.message.is_empty() {
            write!(f, " {}", self.message)?;
        }
        if self.summary || self.count > 1 {
            write!(f, " (x{})", self.count)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct DiagnosticStats {
    pub session_id: u64,
    pub dropped_notifications: u64,
    pub dropped_details: u64,
    pub filtered_logs: u64,
    pub merged_logs: u64,
    pub dropped_logs: u64,
    pub full_log_keys: u64,
    pub busy_logs: u64,
    pub pending_logs: u64,
}

struct Window {
    first: LogRecord,
    until: Instant,
    repeats: u64,
}

struct State {
    start: Instant,
    filter: LogFilter,
    windows: VecDeque<Window>,
    pending: VecDeque<LogRecord>,
    stats: DiagnosticStats,
    last_counts: [u64; 3],
    last_binaural: crate::BinauralStats,
    stopped: bool,
}

pub(super) struct Logs {
    state: Mutex<State>,
    busy: AtomicU64,
}

fn text(input: &str) -> String {
    input[..input.floor_char_boundary(LOG_TEXT_BYTES)].to_owned()
}

impl State {
    fn enqueue(&mut self, row: LogRecord) {
        if self.pending.len() < QUEUE_LIMIT {
            self.pending.push_back(row);
        } else {
            self.stats.dropped_logs += row.count;
        }
    }

    fn expire(&mut self, now: Instant, force: bool) {
        while self
            .windows
            .front()
            .is_some_and(|w| force || now >= w.until)
        {
            let window = self.windows.pop_front().expect("expired window");
            if window.repeats > 0 {
                let mut row = window.first;
                row.count = window.repeats;
                row.summary = true;
                row.elapsed_ms = now.duration_since(self.start).as_millis() as u64;
                self.enqueue(row);
            }
        }
    }

    fn record(
        &mut self,
        code: LogCode,
        resource: &str,
        field: &str,
        clip: Option<usize>,
        message: &str,
        count: u64,
    ) {
        if !self.filter.allows(code) {
            self.stats.filtered_logs += count;
            return;
        }
        let now = Instant::now();
        self.expire(now, false);
        let clip = clip.and_then(|n| u32::try_from(n).ok());
        let resource = text(resource);
        let field = text(field);
        // Do not let verbose progress records exhaust the error aggregation table.
        let aggregate = code.level() <= LogLevel::Warn;
        if aggregate {
            if let Some(w) = self.windows.iter_mut().find(|w| {
                let r = &w.first;
                r.code == code && r.resource == resource && r.field == field && r.clip == clip
            }) {
                w.repeats += count;
                self.stats.merged_logs += count;
                return;
            }
            if self.windows.len() == KEY_LIMIT {
                self.stats.full_log_keys += count;
                return;
            }
        }
        let row = LogRecord {
            code,
            resource,
            field,
            clip,
            message: text(message),
            count,
            summary: false,
            session_id: self.stats.session_id,
            elapsed_ms: now.duration_since(self.start).as_millis() as u64,
        };
        if aggregate {
            self.windows.push_back(Window {
                first: row.clone(),
                until: now + WINDOW,
                repeats: 0,
            });
        }
        self.enqueue(row);
    }

    fn sample(&mut self, shared: &EngineShared) {
        // Read monotonic totals without taking or resetting the metrics source.
        let sources = [
            (
                shared.stream_underruns.load(Ordering::Relaxed),
                LogCode::StreamUnderrun,
                "stream input underrun",
            ),
            (
                shared.stream_failures.load(Ordering::Relaxed),
                LogCode::StreamFailed,
                "playback stream failed",
            ),
            (
                shared.device_errors.count(),
                LogCode::DeviceFailed,
                "audio backend failure",
            ),
        ];
        for (i, (total, code, message)) in sources.into_iter().enumerate() {
            let previous = std::mem::replace(&mut self.last_counts[i], total);
            if total != previous {
                self.record(code, "", "", None, message, total.wrapping_sub(previous));
            }
        }
        let spatial = crate::BinauralStats::unpack(shared.binaural_stats.load(Ordering::Relaxed));
        let previous = std::mem::replace(&mut self.last_binaural, spatial);
        if spatial.target_percent > 0
            && spatial.target_percent == previous.target_percent
            && spatial.voice_limit < previous.voice_limit
        {
            self.record(
                LogCode::SpatialFallback,
                "",
                "binaural_voice_limit",
                None,
                &format!(
                    "adaptive limit {} to {}",
                    previous.voice_limit, spatial.voice_limit
                ),
                1,
            );
        }
        if !self.stopped && !shared.renderer_alive.load(Ordering::Acquire) {
            self.stopped = true;
            self.record(LogCode::EngineStopped, "", "", None, "renderer closed", 1);
        }
    }
}

impl Logs {
    pub(super) fn new(session_id: u64, filter: LogFilter) -> Self {
        let mut state = State {
            start: Instant::now(),
            filter,
            windows: VecDeque::new(),
            pending: VecDeque::new(),
            stats: DiagnosticStats {
                session_id,
                ..Default::default()
            },
            last_counts: [0; 3],
            last_binaural: Default::default(),
            stopped: false,
        };
        state.record(LogCode::EngineStarted, "", "", None, "engine created", 1);
        Self {
            state: Mutex::new(state),
            busy: AtomicU64::new(0),
        }
    }

    pub(super) fn emit(
        &self,
        code: LogCode,
        resource: &str,
        field: &str,
        clip: Option<usize>,
        message: &str,
    ) {
        if let Ok(mut state) = self.state.try_lock() {
            state.record(code, resource, field, clip, message, 1);
        } else {
            self.busy.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl EngineControl {
    fn log_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .logs
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn session_id(&self) -> u64 {
        self.inner.shared.session_id
    }

    /// Change future logging only. Pending records retain their original filter.
    pub fn set_log_filter(&self, filter: LogFilter) {
        let mut state = self.log_state();
        if state.filter != filter {
            state.sample(&self.inner.shared);
            state.expire(Instant::now(), true);
            state.filter = filter;
        }
    }

    /// Host-side adapter failures use the same filter and rate limit as core
    /// failures. Do not report again when the core already produced a record.
    pub fn report_diagnostic(
        &self,
        code: LogCode,
        resource: &str,
        field: &str,
        clip: Option<usize>,
        message: &str,
    ) {
        self.inner.logs.emit(code, resource, field, clip, message);
    }

    /// End open aggregation windows early (for recovery, shutdown or tests).
    pub fn flush_logs(&self) {
        let mut state = self.log_state();
        state.sample(&self.inner.shared);
        state.expire(Instant::now(), true);
    }

    /// Observe counters and drain a bounded batch. No application code runs
    /// under the lock. The caller owns formatting, file I/O and forwarding.
    pub fn read_logs(&self, limit: usize) -> Vec<LogRecord> {
        if limit == 0 {
            return Vec::new();
        }
        let mut state = self.log_state();
        state.sample(&self.inner.shared);
        state.expire(Instant::now(), false);
        let count = limit.min(state.pending.len());
        state.pending.drain(..count).collect()
    }

    pub fn diagnostic_stats(&self) -> DiagnosticStats {
        let state = self.log_state();
        let shared = &self.inner.shared;
        DiagnosticStats {
            dropped_notifications: shared.dropped_notifications.load(Ordering::Relaxed),
            dropped_details: shared.dropped_details.load(Ordering::Relaxed),
            busy_logs: self.inner.logs.busy.load(Ordering::Relaxed),
            pending_logs: state.pending.len() as u64,
            ..state.stats
        }
    }
}

impl EngineControl {
    // These control-side details never enter the renderer's SPSC rings.
    pub(super) fn tracing_inputs(&self) -> bool {
        self.inner
            .logs
            .state
            .try_lock()
            .is_ok_and(|s| s.filter.allows(LogCode::SelectorResolved))
    }

    pub(super) fn trace_selection(
        &self,
        event: &EventDefinition,
        owner: Option<&AudioObject>,
        inputs: Option<&EventParameters>,
        global: &HashMap<String, String>,
        handle: VoiceHandle,
    ) {
        if !self.tracing_inputs() {
            return;
        }
        for (i, clip) in event.clips.iter().enumerate() {
            for req in &clip.selector_requirements {
                let local = req.scope == crate::SelectorScope::Inherited;
                let (source, value) = if local
                    && let Some(v) = inputs.and_then(|p| p.selectors.get(&req.name))
                {
                    ("submission", Some(v))
                } else if local && let Some(v) = owner.and_then(|p| p.selectors.get(&req.name)) {
                    ("object", Some(v))
                } else {
                    ("global", global.get(&req.name))
                };
                self.report_diagnostic(
                    LogCode::SelectorResolved,
                    &event.name,
                    &req.name,
                    Some(i),
                    &format!(
                        "voice={} source={source} match={} expected={} value={value:?}",
                        handle.raw(),
                        value == Some(&req.value),
                        req.value
                    ),
                );
            }
        }
        if let Some(inputs) = inputs {
            for (name, value) in &inputs.parameters {
                self.report_diagnostic(
                    LogCode::ParameterChanged,
                    &event.name,
                    name,
                    None,
                    &format!("voice={} source=instance value={value}", handle.raw()),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_window_emits_one_summary_and_reopens_the_key() {
        let log = Logs::new(17, LogFilter::default());
        for _ in 0..3 {
            log.emit(LogCode::CommandQueueFull, "", "max_commands", None, "full");
        }
        let mut state = log.state.lock().unwrap();
        let deadline = state.windows[0].until;
        state.expire(deadline - Duration::from_millis(1), false);
        assert_eq!(state.pending.len(), 1);
        state.expire(deadline, false);
        state.expire(deadline, false);
        assert_eq!(state.pending.len(), 2);
        assert!(state.pending[1].summary && state.pending[1].count == 2);
        assert!(state.windows.is_empty());
        // A concurrent producer never waits for a host reader.
        log.emit(LogCode::CommandQueueFull, "", "max_commands", None, "full");
        assert_eq!(log.busy.load(Ordering::Relaxed), 1);
    }
}
