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
const PREFILL_TIMEOUT: Duration = Duration::from_secs(5);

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
    pub history: Box<[[f32; 2]; crate::source::HISTORY]>,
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
            && !self.flags.stopped.load(Ordering::Acquire)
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

struct StepOutcome {
    keep: bool,
    decoded: usize,
    ready: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        self.signal(Err("stream session stopped".into()));
    }
}

impl Job {
    fn signal(&mut self, result: Result<(), String>) {
        if let Some(sender) = self.startup.take() {
            let _ = sender.send(result);
        }
    }
    fn restart_pass(&mut self, position: u64) {
        if self
            .decoder
            .as_mut()
            .is_some_and(|d| d.seek_to_frame(position).is_ok())
        {
            self.skip = 0;
        } else {
            self.decoder = None;
            self.skip = position;
        }
        self.pass_pos = position;
        self.pass_emitted = 0;
    }
    /// Return whether to put this session back in the scheduler, the number of
    /// frames actually decoded (including skipped frames), and whether prefill is complete.
    fn step(&mut self, capacity: usize, allowance: usize) -> Result<StepOutcome, String> {
        if self.decoder.is_none() {
            let open = || {
                StreamDecoder::open(&self.source.source, self.source.target_sample_rate)
                    .map_err(|e| e.to_string())
            };
            let mut decoder = open()?;
            if self.skip > 0 {
                if decoder.seek_to_frame(self.skip).is_ok() {
                    self.skip = 0;
                } else {
                    decoder = open()?;
                }
            }
            self.decoder = Some(decoder);
        }
        let free = self.producer.slots();
        if free == 0 {
            return Ok(StepOutcome {
                keep: true,
                decoded: 0,
                ready: false,
            });
        }
        let mut want = free.min(CHUNK).min(allowance);
        if self.looping
            && let Some(end) = self.loop_end
        {
            let remaining = end.saturating_sub(self.pass_pos);
            if remaining == 0 {
                let start = self.loop_start;
                self.restart_pass(start);
                return Ok(StepOutcome {
                    keep: true,
                    decoded: 0,
                    ready: false,
                });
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
                if self.pass_emitted == 0 || self.loop_end.is_some_and(|end| self.pass_pos < end) {
                    return Err("stream ended outside the requested loop region".into());
                }
                let start = self.loop_start;
                self.restart_pass(start);
                return Ok(StepOutcome {
                    keep: true,
                    decoded: 0,
                    ready: false,
                });
            }
            return Ok(StepOutcome {
                keep: false,
                decoded: 0,
                ready: false,
            });
        };
        let decoded = chunk.frames;
        let skip = self.skip.min(decoded as u64) as usize;
        self.skip -= skip as u64;
        let left = chunk.channel(0);
        let right = chunk.channel(usize::from(chunk.channels > 1));
        for i in skip..decoded {
            self.producer
                .push(StreamFrame {
                    left: left[i],
                    right: right[i],
                })
                .expect("single producer reserved the chunk");
        }
        let emitted = (decoded - skip) as u64;
        self.pass_pos += emitted;
        self.pass_emitted += emitted;
        Ok(StepOutcome {
            keep: true,
            decoded,
            ready: capacity - self.producer.slots() >= PREFILL,
        })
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
    // Keep enough credit across worker wakeups even when many sessions share
    // the 2 ms scheduler timer. Individual dispatches remain capped at CHUNK.
    fn burst_frames(&self) -> f64 {
        (self.bandwidth_frames_per_second as f64 * 0.020).max(CHUNK as f64)
    }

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
                    // Dispatches can consume very different token counts. FIFO
                    // within a water band could repeatedly give the last few
                    // tokens to a nearly empty stream. Prefer the smallest
                    // actual buffer. Sequential seeks get a virtual half-prefill
                    // until they can produce PCM, so live rings cannot starve.
                    let urgency = if job.decoder.is_some() && job.skip > 0 {
                        free.min(self.capacity - PREFILL / 2)
                    } else {
                        free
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
                    .min(self.burst_frames());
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
    /// Refund the part of a reserved allowance that was not actually decoded.
    fn settle(&self, reserved: usize, decoded: usize) {
        let refund = reserved.saturating_sub(decoded);
        let extra = decoded.saturating_sub(reserved);
        if refund == 0 && extra == 0 {
            return;
        }
        let mut budget = self.bandwidth.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let elapsed = now.duration_since(budget.updated).as_secs_f64();
        budget.tokens =
            (budget.tokens + elapsed * self.bandwidth_frames_per_second as f64 + refund as f64
                - extra as f64)
                .clamp(0.0, self.burst_frames());
        budget.updated = now;
        drop(budget);
        self.wake.notify_one();
    }
    fn run(&self) {
        while let Some((mut job, allowance)) = self.take() {
            if job.flags.stopped.load(Ordering::Acquire) {
                self.settle(allowance, 0);
                continue;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                job.step(self.capacity, allowance)
            }));
            let outcome = match result {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(err)) => {
                    self.settle(allowance, 0);
                    job.failed.store(true, Ordering::Release);
                    job.finished.store(true, Ordering::Release);
                    job.signal(Err(err));
                    continue;
                }
                Err(_) => {
                    self.settle(allowance, 0);
                    job.failed.store(true, Ordering::Release);
                    job.finished.store(true, Ordering::Release);
                    job.signal(Err("stream decoder panicked".into()));
                    continue;
                }
            };
            self.settle(allowance, outcome.decoded);
            if outcome.ready {
                job.signal(Ok(()));
            }
            if outcome.keep {
                let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
                jobs.push(job);
                self.wake.notify_one();
            } else {
                job.finished.store(true, Ordering::Release);
                let any = job.producer.slots() < self.capacity;
                job.signal(if any {
                    Ok(())
                } else {
                    Err("no samples at stream start".into())
                });
            }
        }
    }
}

fn wait_for_startup(
    rx: &mpsc::Receiver<Result<(), String>>,
    timeout: Duration,
) -> Result<(), EngineError> {
    // Synchronous play and seek have one deadline, including partial reads and skips.
    match rx.recv_timeout(timeout) {
        Ok(result) => result.map_err(EngineError::Stream),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(EngineError::Stream(
            "stream worker stopped before prefill".into(),
        )),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(EngineError::Stream("stream prefill timed out".into()))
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
            count
                * (self.scheduler.capacity + crate::source::HISTORY)
                * std::mem::size_of::<StreamFrame>(),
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
            wait_for_startup(&rx, PREFILL_TIMEOUT)?;
        }
        Ok((
            StreamHandle {
                history: Box::new([[0.; 2]; crate::source::HISTORY]),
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

    fn test_wav(frames: usize) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
            for _ in 0..frames {
                writer
                    .write_sample((0.5_f32 * i16::MAX as f32) as i16)
                    .unwrap();
            }
            writer.finalize().unwrap();
        }
        cursor.into_inner()
    }

    fn streaming_source(frames: usize) -> Arc<StreamingSource> {
        Arc::new(StreamingSource {
            source: kokoro_decoder::StreamSource::Bytes {
                data: test_wav(frames).into(),
                extension: Some("wav".into()),
            },
            target_sample_rate: 48_000,
        })
    }

    fn test_job(
        source: Arc<StreamingSource>,
        looping: bool,
        loop_region: (u64, Option<u64>),
        start_frame: u64,
        capacity: usize,
    ) -> (Job, Consumer<StreamFrame>) {
        let (producer, consumer) = RingBuffer::new(capacity);
        let job = Job {
            producer,
            source,
            decoder: None,
            looping,
            loop_start: if looping { loop_region.0 } else { 0 },
            loop_end: if looping { loop_region.1 } else { None },
            skip: start_frame,
            pass_pos: start_frame,
            pass_emitted: 0,
            finished: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            flags: Arc::new(Flags::default()),
            startup: None,
            _permit: Arc::new(Permit(Arc::new(AtomicUsize::new(1)))),
        };
        (job, consumer)
    }

    fn test_scheduler(tokens: f64, bandwidth_frames_per_second: u64) -> Scheduler {
        Scheduler {
            jobs: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            stopping: AtomicBool::new(false),
            capacity: 4096,
            limit: 1,
            used: Arc::new(AtomicUsize::new(0)),
            bandwidth_frames_per_second,
            bandwidth: Mutex::new(BandwidthBudget {
                tokens,
                updated: Instant::now(),
            }),
        }
    }

    #[test]
    fn tight_budget_refills_the_emptiest_live_ring_before_a_safer_one() {
        let s = test_scheduler(CHUNK as f64, 0);
        let (mut first, _a) = test_job(streaming_source(4096), true, (0, None), 0, 4096);
        let (mut urgent, _b) = test_job(streaming_source(4096), true, (0, None), 0, 4096);
        first.step(4096, 1024).unwrap();
        urgent.step(4096, 32).unwrap();
        let expected = urgent.flags.clone();
        s.jobs.lock().unwrap().extend([first, urgent]);
        let (selected, allowance) = s.take().unwrap();
        assert!(Arc::ptr_eq(&expected, &selected.flags));
        assert_eq!(allowance, CHUNK);
    }

    #[test]
    fn loop_reentry_does_not_spend_the_decode_budget_on_the_intro() {
        let (mut job, consumer) = test_job(
            streaming_source(48000),
            true,
            (36000, Some(36512)),
            36000,
            4096,
        );
        for pass in 1..=3 {
            let step = job.step(4096, 1024).unwrap();
            assert_eq!(step.decoded, 512);
            assert_eq!(consumer.slots(), 512 * pass);
            assert_eq!(job.step(4096, 1024).unwrap().decoded, 0);
        }
    }

    #[test]
    fn actual_eof_rejects_an_unreachable_loop_instead_of_replaying_the_intro() {
        let (mut job, _) = test_job(streaming_source(400), true, (500, Some(600)), 0, 4096);
        assert_eq!(job.step(4096, 1024).unwrap().decoded, 400);
        assert!(job.step(4096, 1024).is_err());
    }

    #[test]
    fn step_bills_decoded_frames_including_skip_and_loop_restart() {
        let (mut job, consumer) = test_job(streaming_source(500), true, (20, Some(100)), 20, 4096);
        // Force the sequential fallback, including its charge for discarded PCM.
        job.decoder = Some(StreamDecoder::open(&job.source.source, 48000).unwrap());
        let first = job.step(4096, 1024).unwrap();
        assert!(first.keep);
        assert_eq!(first.decoded, 80);
        assert_eq!(consumer.slots(), 60);

        let scheduler = test_scheduler(0.0, 0);
        scheduler.settle(1024, first.decoded);
        assert_eq!(scheduler.bandwidth.lock().unwrap().tokens, 944.0);

        let second = job.step(4096, 1024).unwrap();
        assert!(second.keep);
        assert_eq!(second.decoded, 20);
        assert_eq!(consumer.slots(), 80);

        let wrap = job.step(4096, 1024).unwrap();
        assert!(wrap.keep);
        assert_eq!(wrap.decoded, 0);
        assert_eq!(consumer.slots(), 80);
    }

    #[test]
    fn short_read_refunds_unrequested_allowance() {
        let (mut job, consumer) = test_job(streaming_source(50), false, (0, None), 0, 4096);
        let first = job.step(4096, 1024).unwrap();
        assert!(first.keep);
        assert_eq!(first.decoded, 50);
        assert_eq!(consumer.slots(), 50);
        let scheduler = test_scheduler(0.0, 0);
        scheduler.settle(1024, first.decoded);
        assert_eq!(scheduler.bandwidth.lock().unwrap().tokens, 974.0);

        let eof = job.step(4096, 1024).unwrap();
        assert!(!eof.keep);
        assert_eq!(eof.decoded, 0);
    }

    #[test]
    fn settle_refunds_unused_allowance() {
        let scheduler = test_scheduler(0.0, 0);
        scheduler.settle(1024, 0);
        assert_eq!(scheduler.bandwidth.lock().unwrap().tokens, 1024.0);
        scheduler.bandwidth.lock().unwrap().tokens = 0.0;
        scheduler.settle(1024, 1024);
        assert_eq!(scheduler.bandwidth.lock().unwrap().tokens, 0.0);
    }

    #[test]
    fn looping_prefill_recovers_unused_tokens_under_low_bandwidth() {
        let manager = StreamManager::new(48_000, 2, 4_000).unwrap();
        let started = Instant::now();
        let (handle, _control) = manager
            .open(1, streaming_source(64), true, (0, Some(64)), 0, true)
            .unwrap();
        assert!(handle.consumer.slots() >= PREFILL);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "prefill took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn partial_prefill_does_not_extend_startup_deadline() {
        let (mut job, consumer) = test_job(streaming_source(4096), false, (0, None), 0, 4096);
        let (tx, rx) = mpsc::sync_channel(1);
        job.startup = Some(tx);
        assert!(!job.step(4096, CHUNK).unwrap().ready);
        assert_eq!(consumer.slots(), CHUNK);
        let err = wait_for_startup(&rx, Duration::from_millis(10)).unwrap_err();
        assert!(matches!(err, EngineError::Stream(ref msg) if msg.contains("timed out")));
    }

    #[test]
    fn startup_wait_times_out_without_progress_and_reports_disconnect() {
        let (tx, rx) = mpsc::sync_channel(1);
        let started = Instant::now();
        let err = wait_for_startup(&rx, Duration::from_millis(30)).unwrap_err();
        assert!(matches!(err, EngineError::Stream(_)));
        assert!(started.elapsed() >= Duration::from_millis(25));
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(tx);

        let (tx, rx) = mpsc::sync_channel(1);
        drop(tx);
        let err = wait_for_startup(&rx, PREFILL_TIMEOUT).unwrap_err();
        assert!(matches!(err, EngineError::Stream(ref msg) if msg.contains("stopped")));
    }
}
