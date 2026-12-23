use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
}

/// Control-side thread ownership for a streaming session.
pub(crate) struct StreamControl {
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) join: Option<JoinHandle<()>>,
}

impl StreamControl {
    pub(crate) fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

const CHUNK_FRAMES: usize = 1024;
const RING_SECONDS_DIVISOR: usize = 4;
const MAX_RING_FRAMES: usize = 65_536;
const PUSH_RETRY: Duration = Duration::from_micros(200);

/// Starts a background decoder thread filling a lock-free ring buffer.
///
/// Returns the audio-thread consumer handle and the control-side thread
/// ownership. Waits until the first frames are queued (or the producer fails)
/// so playback starts without an initial underrun.
pub(crate) fn spawn_stream(
    id: u64,
    source: Arc<StreamingSource>,
    looping: bool,
) -> Result<(StreamHandle, StreamControl), String> {
    let decoder = StreamDecoder::open(&source.source, source.target_sample_rate)
        .map_err(|err| err.to_string())?;
    let target_rate = source.target_sample_rate.max(1) as usize;
    let capacity = (target_rate / RING_SECONDS_DIVISOR).clamp(2048, MAX_RING_FRAMES);
    let prefill = 2048.min(capacity);
    let (producer, consumer) = RingBuffer::<StreamFrame>::new(capacity);
    let stop = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));

    let thread_stop = Arc::clone(&stop);
    let thread_finished = Arc::clone(&finished);
    let thread_ready = Arc::clone(&ready);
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
                    stop: thread_stop,
                    finished: thread_finished,
                    ready: thread_ready,
                    prefill,
                },
            );
        })
        .map_err(|err| err.to_string())?;

    let started = Instant::now();
    while !ready.load(Ordering::Acquire) && !finished.load(Ordering::Acquire) {
        if started.elapsed() > Duration::from_secs(5) {
            stop.store(true, Ordering::Release);
            let _ = join.join();
            return Err("timed out while starting stream".to_string());
        }
        thread::sleep(Duration::from_millis(1));
    }
    if !ready.load(Ordering::Acquire) {
        stop.store(true, Ordering::Release);
        let _ = join.join();
        return Err("failed to decode initial stream chunk".to_string());
    }

    Ok((
        StreamHandle {
            id,
            consumer,
            finished,
        },
        StreamControl {
            stop,
            join: Some(join),
        },
    ))
}

struct ProducerFlags {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    prefill: usize,
}

fn producer_loop(
    mut decoder: StreamDecoder,
    mut producer: Producer<StreamFrame>,
    source: Arc<StreamingSource>,
    looping: bool,
    flags: ProducerFlags,
) {
    let ProducerFlags {
        stop,
        finished,
        ready,
        prefill,
    } = flags;
    let target_rate = source.target_sample_rate;
    let mut pushed_frames = 0usize;
    'producer: loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let chunk = match decoder.read_chunk(CHUNK_FRAMES) {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                if looping {
                    match StreamDecoder::open(&source.source, target_rate) {
                        Ok(next) => {
                            decoder = next;
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                break;
            }
            Err(_) => break,
        };

        let channels = chunk.channels as usize;
        for frame in 0..chunk.frames {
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
                match producer.push(stream_frame) {
                    Ok(()) => break,
                    Err(_) => thread::sleep(PUSH_RETRY),
                }
            }
            pushed_frames += 1;
            if pushed_frames >= prefill {
                ready.store(true, Ordering::Release);
            }
        }
    }
    ready.store(true, Ordering::Release);
    finished.store(true, Ordering::Release);
}
