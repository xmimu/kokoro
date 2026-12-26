//! Engine-local stream scheduler. Workers own decoders; control and workers share the job mutex.
//! Each dispatch reads at most one chunk; the renderer owns the consumer alone.
use crate::EngineError;
use kokoro_assets::StreamingSource;
use kokoro_decoder::StreamDecoder;
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use std::time::Instant;

const CHUNK: usize = 1024;
const PREFILL: usize = 2048;

#[cfg(test)]
thread_local! {
    // Inject a partial startup failure on this test's control thread only.
    static FAIL_SECOND_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamFrame {
    pub left: f32,
    pub right: f32,
}

pub(crate) struct StreamHandle {
    pub id: u64,
    pub consumer: Consumer<StreamFrame>,
    pub flags: Arc<Flags>,
    pub finished: Arc<AtomicBool>,
    pub failed: Arc<AtomicBool>,
}

impl StreamHandle {
    // Change worker state when the renderer actually consumes the pause/seek.
    // An early producer pause could strand an offline block awaiting input.
    pub fn set_paused(&self, value: bool) {
        self.flags.paused.store(value, Ordering::Release);
    }

    /// Offline only. A worker publishes EOF on success, failure and shutdown.
    pub fn wait_for_prefill(&self) {
        while self.preparing() {
            thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn preparing(&self) -> bool {
        !self.finished.load(Ordering::Acquire)
            && self.consumer.slots() < PREFILL.min(self.consumer.buffer().capacity())
    }
}

#[derive(Default)]
pub(crate) struct Flags {
    stopped: AtomicBool,
    paused: AtomicBool,
    // Resume can refill PCM before the next callback. Only the renderer can
    // pause the decoder, after it no longer needs input for the current block.
    prefetch: AtomicBool,
}

impl Flags {
    pub fn parked(&self) -> bool {
        self.paused.load(Ordering::Acquire) && !self.prefetch.load(Ordering::Acquire)
    }
}

pub(crate) struct StreamControl {
    flags: Arc<Flags>,
    scheduler: Arc<Scheduler>,
    _permit: Arc<Permit>,
}

impl StreamControl {
    pub fn request_prefetch(&self, enabled: bool) {
        self.flags.prefetch.store(enabled, Ordering::Release);
        if enabled {
            // Synchronize with the worker's check-then-wait so the wakeup
            // cannot be lost. This runs only on the control thread.
            let _jobs = self
                .scheduler
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.scheduler.wake.notify_one();
        }
    }
}

impl Drop for StreamControl {
    fn drop(&mut self) {
        self.flags.stopped.store(true, Ordering::Release);
        self.scheduler.wake.notify_all();
    }
}

struct Permit(Arc<AtomicUsize>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Job {
    producer: Producer<StreamFrame>,
    source: Arc<StreamingSource>,
    decoder: Option<StreamDecoder>,
    looping: bool,
    loop_start: u64,
    loop_end: Option<u64>,
    skip: u64,
    pass_pos: u64,
    pass_emitted: u64,
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    flags: Arc<Flags>,
    startup: Option<mpsc::SyncSender<Result<(), String>>>,
    _permit: Arc<Permit>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
    }
}

impl Job {
    fn signal(&mut self, result: Result<(), String>) {
        if let Some(sender) = self.startup.take() {
            let _ = sender.send(result);
        }
    }
    fn restart_pass(&mut self, position: u64) {
        self.decoder = None;
        self.skip = position;
        self.pass_pos = position;
        self.pass_emitted = 0;
    }
    /// Return true to put this session back in the scheduler.
    fn step(&mut self, capacity: usize, allowance: usize) -> Result<bool, String> {
        if self.decoder.is_none() {
            self.decoder = Some(
                StreamDecoder::open(&self.source.source, self.source.target_sample_rate)
                    .map_err(|e| e.to_string())?,
            );
        }
        let free = self.producer.slots();
        if free == 0 {
            return Ok(true);
        }
        let mut want = free.min(CHUNK).min(allowance);
        if self.looping
            && let Some(end) = self.loop_end
        {
            let remaining = end.saturating_sub(self.pass_pos);
            if remaining == 0 {
                let start = self.loop_start;
                self.restart_pass(start);
                return Ok(true);
            }
            want = want.min(remaining.min(usize::MAX as u64) as usize);
        }
        let Some(chunk) = self
            .decoder
            .as_mut()
            .unwrap()
            .read_chunk(want)
            .map_err(|e| e.to_string())?
        else {
            if self.looping {
                if self.pass_emitted == 0 {
                    if self.pass_pos > 0 {
                        self.loop_start = 0;
                        self.loop_end = None;
                        self.restart_pass(0);
                        return Ok(true);
                    }
                    return Ok(false);
                }
                let start = self.loop_start;
                self.restart_pass(start);
                return Ok(true);
            }
            return Ok(false);
        };
        let skip = self.skip.min(chunk.frames as u64) as usize;
        self.skip -= skip as u64;
        let left = chunk.channel(0);
        let right = chunk.channel(usize::from(chunk.channels > 1));
        for i in skip..chunk.frames {
            self.producer
                .push(StreamFrame {
                    left: left[i],
                    right: right[i],
                })
                .expect("single producer reserved the chunk");
        }
        let emitted = (chunk.frames - skip) as u64;
        self.pass_pos += emitted;
        self.pass_emitted += emitted;
        if capacity - self.producer.slots() >= PREFILL {
            self.signal(Ok(()));
        }
        Ok(true)
    }
}

struct Scheduler {
    jobs: Mutex<Vec<Job>>,
    wake: Condvar,
    stopping: AtomicBool,
    capacity: usize,
    limit: usize,
    used: Arc<AtomicUsize>,
    bandwidth_frames_per_second: u64,
    bandwidth: Mutex<BandwidthBudget>,
}

struct BandwidthBudget {
    tokens: f64,
    updated: Instant,
}

impl Scheduler {
    fn acquire_permit(&self) -> Result<Arc<Permit>, EngineError> {
        // Rust 1.94 lacks stable try_update, and 1.101 deprecates fetch_update.
        let mut used = self.used.load(Ordering::Acquire);
        while used < self.limit {
            match self.used.compare_exchange_weak(
                used,
                used + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(Arc::new(Permit(self.used.clone()))),
                Err(current) => used = current,
            }
        }
        Err(EngineError::CapacityExceeded("stream sessions"))
    }

    fn take(&self) -> Option<(Job, usize)> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.stopping.load(Ordering::Acquire) {
                return None;
            }
            // Ties go to the oldest dispatch. Never hold the scheduler mutex
            // across I/O. Full rings are checked periodically without asking
            // the real-time consumer to signal a condition variable.
            let candidate = jobs
                .iter()
                .enumerate()
                .filter_map(|(index, job)| {
                    if job.flags.stopped.load(Ordering::Acquire) {
                        return Some((index, usize::MAX, true));
                    }
                    let free = job.producer.slots();
                    // Round-robin within urgency bands. A long seek can stay
                    // empty for many chunks and must not starve live streams.
                    let buffered = self.capacity - free;
                    let urgency = if buffered < PREFILL {
                        2
                    } else if buffered < self.capacity / 2 {
                        1
                    } else {
                        0
                    };
                    (free > 0 && !job.flags.parked()).then_some((index, urgency, false))
                })
                .min_by_key(|(_, priority, _)| usize::MAX - priority);
            if let Some((index, _, stopped)) = candidate {
                if stopped {
                    return Some((jobs.remove(index), 0));
                }
                let mut budget = self.bandwidth.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let elapsed = now.duration_since(budget.updated).as_secs_f64();
                budget.tokens = (budget.tokens + elapsed * self.bandwidth_frames_per_second as f64)
                    .min(CHUNK as f64);
                budget.updated = now;
                let allowance = (budget.tokens.floor() as usize)
                    .min(jobs[index].producer.slots())
                    .min(CHUNK);
                if allowance > 0 {
                    budget.tokens -= allowance as f64;
                    return Some((jobs.remove(index), allowance));
                }
            }
            jobs = if jobs.is_empty() {
                self.wake.wait(jobs).unwrap_or_else(|e| e.into_inner())
            } else {
                self.wake
                    .wait_timeout(jobs, Duration::from_millis(2))
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            };
        }
    }
    fn run(&self) {
        while let Some((mut job, allowance)) = self.take() {
            if job.flags.stopped.load(Ordering::Acquire) {
                continue;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                job.step(self.capacity, allowance)
            }))
            .unwrap_or_else(|_| Err("stream decoder panicked".into()));
            match result {
                Ok(true) => {
                    let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                    jobs.push(job);
                    self.wake.notify_one();
                }
                Ok(false) => {
                    job.finished.store(true, Ordering::Release);
                    let any = job.producer.slots() < self.capacity;
                    job.signal(if any {
                        Ok(())
                    } else {
                        Err("no samples at stream start".into())
                    });
                }
                Err(err) => {
                    job.failed.store(true, Ordering::Release);
                    job.finished.store(true, Ordering::Release);
                    job.signal(Err(err));
                }
            }
        }
    }
}

pub(crate) struct StreamManager {
    scheduler: Arc<Scheduler>,
    workers: Vec<JoinHandle<()>>,
}
impl StreamManager {
    pub fn new(rate: u32, limit: usize, bandwidth_frames_per_second: u64) -> Result<Self, String> {
        if bandwidth_frames_per_second == 0 {
            return Err("stream bandwidth must be greater than zero".into());
        }
        let scheduler = Arc::new(Scheduler {
            jobs: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            stopping: AtomicBool::new(false),
            capacity: (rate as usize / 4).clamp(PREFILL, 65536),
            limit,
            used: Arc::new(AtomicUsize::new(0)),
            bandwidth_frames_per_second,
            bandwidth: Mutex::new(BandwidthBudget {
                tokens: CHUNK as f64,
                updated: Instant::now(),
            }),
        });
        let mut manager = Self {
            scheduler,
            workers: Vec::new(),
        };
        for i in 0..limit.min(2) {
            #[cfg(test)]
            if i == 1 && FAIL_SECOND_WORKER.replace(false) {
                return Err("injected worker creation failure".into());
            }
            let scheduler = manager.scheduler.clone();
            manager.workers.push(
                thread::Builder::new()
                    .name(format!("kokoro-stream-{i}"))
                    .spawn(move || scheduler.run())
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(manager)
    }
    pub fn usage(&self) -> (usize, usize) {
        let count = self.scheduler.used.load(Ordering::Acquire);
        (
            count,
            count * self.scheduler.capacity * std::mem::size_of::<StreamFrame>(),
        )
    }
    pub fn open(
        &self,
        id: u64,
        source: Arc<StreamingSource>,
        looping: bool,
        loop_region: (u64, Option<u64>),
        start_frame: u64,
        wait: bool,
    ) -> Result<(StreamHandle, StreamControl), EngineError> {
        let (loop_start, loop_end) = loop_region;
        let scheduler = &self.scheduler;
        let permit = scheduler.acquire_permit()?;
        let (producer, consumer) = RingBuffer::new(scheduler.capacity);
        let flags = Arc::new(Flags::default());
        let finished = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let owner = StreamControl {
            flags: flags.clone(),
            scheduler: scheduler.clone(),
            _permit: permit.clone(),
        };
        let (tx, rx) = mpsc::sync_channel(1);
        scheduler
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Job {
                producer,
                source,
                decoder: None,
                looping,
                loop_start: if looping { loop_start } else { 0 },
                loop_end: if looping { loop_end } else { None },
                skip: start_frame,
                pass_pos: start_frame,
                pass_emitted: 0,
                finished: finished.clone(),
                failed: failed.clone(),
                flags: flags.clone(),
                startup: wait.then_some(tx),
                _permit: permit,
            });
        scheduler.wake.notify_one();
        if wait {
            rx.recv_timeout(Duration::from_secs(5))
                .map_err(|err| EngineError::Stream(err.to_string()))?
                .map_err(EngineError::Stream)?;
        }
        Ok((
            StreamHandle {
                id,
                consumer,
                flags,
                finished,
                failed,
            },
            owner,
        ))
    }
}
impl Drop for StreamManager {
    fn drop(&mut self) {
        {
            let _guard = self
                .scheduler
                .jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.scheduler.stopping.store(true, Ordering::Release);
            self.scheduler.wake.notify_all();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipDefinition, EngineConfig, EventDefinition, create_engine};
    use kokoro_types::BusId;

    #[test]
    fn partial_worker_startup_is_retryable_for_configure_and_play() {
        for (explicit_first, explicit_retry) in
            [(true, true), (false, false), (true, false), (false, true)]
        {
            let (c, mut r) = create_engine(EngineConfig::default()).unwrap();
            let asset = c
                .load_asset_bytes_streaming(
                    "tone",
                    include_bytes!("../../../testdata/tone_440_1s.wav"),
                    Some("wav"),
                )
                .unwrap();
            c.register_event(
                EventDefinition::new("tone", BusId::MASTER)
                    .with_clip(ClipDefinition::new(c.asset(asset).unwrap())),
            )
            .unwrap();
            FAIL_SECOND_WORKER.set(true);
            let failed = if explicit_first {
                c.configure_streams(2)
            } else {
                c.play_event("tone").map(|_| ())
            };
            assert!(
                matches!(failed, Err(EngineError::Stream(ref msg)) if msg == "injected worker creation failure")
            );
            assert_eq!(c.stream_usage(), (0, 0));
            if explicit_retry {
                c.configure_streams(2).unwrap();
            }
            c.play_event("tone").unwrap();
            r.render_block(64);
            assert_eq!(c.stats().total_plays, 1);
            assert_eq!(c.stream_usage().0, 1);
            assert!(matches!(
                c.configure_streams(2),
                Err(EngineError::InvalidValue(_))
            ));
        }
    }
}
