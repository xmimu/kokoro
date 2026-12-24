use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use kokoro_assets::StreamingSource;
use kokoro_decoder::StreamDecoder;
use rtrb::{Consumer, Producer, RingBuffer};

/// One stereo frame queued between the background decoder and the audio thread.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamFrame {
    pub(crate) left: f32,
    pub(crate) right: f32,
}

/// Audio-thread half of a streaming session.
pub(crate) struct StreamHandle {
    pub(crate) id: u64,
    pub(crate) consumer: Consumer<StreamFrame>,
    pub(crate) finished: Arc<AtomicBool>,
    pub(crate) failed: Arc<AtomicBool>,
}

/// Control-side thread ownership for a streaming session.
pub(crate) struct StreamControl {
    paused: Arc<AtomicBool>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) join: Option<JoinHandle<()>>,
}

impl StreamControl {
    pub(crate) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if !paused && let Some(join) = &self.join {
            join.thread().unpark();
        }
    }

    pub(crate) fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            join.thread().unpark();
            let _ = join.join();
        }
    }
}

impl Drop for StreamControl {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

const CHUNK_FRAMES: usize = 1024;
const RING_SECONDS_DIVISOR: usize = 4;
const MAX_RING_FRAMES: usize = 65_536;

/// Starts a background decoder thread filling a lock-free ring buffer.
///
/// Returns the audio-thread consumer handle and the control-side thread
/// ownership. Waits until the first frames are queued (or the producer fails)
/// so playback starts without an initial underrun.
pub(crate) fn spawn_stream(
    id: u64,
    source: Arc<StreamingSource>,
    looping: bool,
    start_frame: u64,
) -> Result<(StreamHandle, StreamControl), String> {
    let decoder = StreamDecoder::open(&source.source, source.target_sample_rate)
        .map_err(|err| err.to_string())?;
    let target_rate = source.target_sample_rate.max(1) as usize;
    let capacity = (target_rate / RING_SECONDS_DIVISOR).clamp(2048, MAX_RING_FRAMES);
    let prefill = 2048.min(capacity);
    let (producer, consumer) = RingBuffer::<StreamFrame>::new(capacity);
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let thread_paused = paused.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let (ready, startup) = mpsc::sync_channel(1);
    let failed = Arc::new(AtomicBool::new(false));

    let thread_stop = Arc::clone(&stop);
    let thread_finished = Arc::clone(&finished);
    let thread_failed = Arc::clone(&failed);
    let thread_source = Arc::clone(&source);

    let join = thread::Builder::new()
        .name(format!("kokoro-stream-{id}"))
        .spawn(move || {
            producer_loop(
                decoder,
                producer,
                thread_source,
                looping,
                ProducerFlags {
                    paused: thread_paused,
                    // Refill in batches. A 1/64 ring interval leaves room for
                    // pitch up to 16x; only the worker ever parks or wakes.
                    retry: Duration::from_secs_f64(
                        (capacity as f64 / target_rate as f64 / 64.0).min(0.004),
                    ),
                    stop: thread_stop,
                    finished: thread_finished,
                    ready,
                    failed: thread_failed,
                    prefill,
                    skip_frames: start_frame,
                },
            );
        })
        .map_err(|err| err.to_string())?;

    let status = startup.recv_timeout(Duration::from_secs(5));
    if status != Ok(true) || failed.load(Ordering::Acquire) {
        stop.store(true, Ordering::Release);
        join.thread().unpark();
        let _ = join.join();
        if status == Err(mpsc::RecvTimeoutError::Timeout) {
            return Err("timed out while starting stream".to_string());
        }
        return Err("failed to decode initial stream chunk".to_string());
    }

    Ok((
        StreamHandle {
            id,
            consumer,
            finished,
            failed,
        },
        StreamControl {
            paused,
            stop,
            join: Some(join),
        },
    ))
}

struct ProducerFlags {
    paused: Arc<AtomicBool>,
    retry: Duration,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    ready: mpsc::SyncSender<bool>,
    failed: Arc<AtomicBool>,
    prefill: usize,
    skip_frames: u64,
}

struct Completion {
    finished: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}
impl Drop for Completion {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.failed.store(true, Ordering::Release);
        }
        self.finished.store(true, Ordering::Release);
    }
}

fn producer_loop(
    mut decoder: StreamDecoder,
    mut producer: Producer<StreamFrame>,
    source: Arc<StreamingSource>,
    looping: bool,
    flags: ProducerFlags,
) {
    let ProducerFlags {
        paused,
        retry,
        stop,
        finished,
        ready,
        failed,
        prefill,
        mut skip_frames,
    } = flags;
    let target_rate = source.target_sample_rate;
    let _completion = Completion {
        finished: finished.clone(),
        failed: failed.clone(),
    };
    let mut pushed_frames = 0usize;
    let mut file_frames = 0u64;
    'producer: loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let chunk = match decoder.read_chunk(CHUNK_FRAMES) {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                if looping && file_frames > 0 {
                    skip_frames %= file_frames;
                    match StreamDecoder::open(&source.source, target_rate) {
                        Ok(next) => {
                            decoder = next;
                            file_frames = 0;
                            continue;
                        }
                        Err(_) => {
                            failed.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
                break;
            }
            Err(_) => {
                failed.store(true, Ordering::Release);
                break;
            }
        };

        let channels = chunk.channels as usize;
        let mut start_frame = 0usize;
        if skip_frames > 0 {
            let frames = chunk.frames as u64;
            file_frames = file_frames.saturating_add(frames);
            if skip_frames >= frames {
                skip_frames -= frames;
                continue;
            }
            start_frame = skip_frames as usize;
            skip_frames = 0;
        } else {
            file_frames = file_frames.saturating_add(chunk.frames as u64);
        }
        for frame in start_frame..chunk.frames {
            let left = chunk.channel(0)[frame];
            let right = if channels >= 2 {
                chunk.channel(1)[frame]
            } else {
                left
            };
            let stream_frame = StreamFrame { left, right };
            loop {
                if stop.load(Ordering::Acquire) {
                    break 'producer;
                }
                if paused.load(Ordering::Acquire) {
                    thread::park();
                    continue;
                }
                match producer.push(stream_frame) {
                    Ok(()) => break,
                    Err(_) => thread::park_timeout(retry),
                }
            }
            pushed_frames += 1;
            if pushed_frames == prefill {
                let _ = ready.send(true);
            }
        }
    }
    finished.store(true, Ordering::Release);
    // Short streams must publish EOF before the caller can start playback.
    if pushed_frames < prefill {
        let _ = ready.send(pushed_frames > 0);
    }
}
