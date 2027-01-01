//! Bounded, cancellable decoding jobs. Neither jobs nor completed PCM can grow
//! without bound when the host stops polling its load handles.
use kokoro_assets::{AssetError, PreparedPcm};
use kokoro_decoder::{DecodeError, StreamDecoder, StreamSource};
use kokoro_types::AudioBuffer;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;

pub(crate) const MAX_LOADS: usize = 16;
type LoadTicket = (
    mpsc::Receiver<Result<LoadedAudio, AssetError>>,
    Arc<AtomicBool>,
);

pub(crate) struct Budget {
    pub used: usize,
    pub limit: usize,
}
struct Accounting {
    budget: Mutex<Budget>,
}
pub(crate) struct Permit {
    accounting: Arc<Accounting>,
    bytes: usize,
}
impl Permit {
    pub fn release_locked(&mut self, budget: &mut Budget) {
        budget.used -= self.bytes;
        self.bytes = 0;
    }
    fn resize(&mut self, bytes: usize) -> Result<(), AssetError> {
        let mut budget = self
            .accounting
            .budget
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if bytes > self.bytes {
            let additional = bytes - self.bytes;
            budget.used = budget
                .used
                .checked_add(additional)
                .filter(|used| *used <= budget.limit)
                .ok_or(AssetError::MemoryBudgetExceeded {
                    used_bytes: budget.used,
                    requested_bytes: additional,
                    budget_bytes: budget.limit,
                })?;
        } else {
            budget.used -= self.bytes - bytes;
        }
        self.bytes = bytes;
        Ok(())
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.accounting
                .budget
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .used -= self.bytes;
        }
    }
}

pub(crate) struct LoadedAudio {
    pub buffer: PreparedPcm,
    pub original_rate: u32,
    pub permit: Permit,
}

struct Job {
    source: StreamSource,
    rate: u32,
    cancel: Arc<AtomicBool>,
    result: mpsc::Sender<Result<LoadedAudio, AssetError>>,
    permit: Permit,
}

pub(crate) struct AssetLoader {
    jobs: Arc<JobQueue>,
    workers: Vec<JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    accounting: Arc<Accounting>,
}

struct JobQueue {
    pending: Mutex<VecDeque<Job>>,
    wake: Condvar,
}

impl AssetLoader {
    pub fn new() -> Result<Self, std::io::Error> {
        let mut pool = Self {
            jobs: Arc::new(JobQueue {
                pending: Mutex::new(VecDeque::with_capacity(MAX_LOADS)),
                wake: Condvar::new(),
            }),
            workers: Vec::new(),
            stopping: Arc::new(AtomicBool::new(false)),
            accounting: Arc::new(Accounting {
                budget: Mutex::new(Budget {
                    used: 0,
                    limit: usize::MAX,
                }),
            }),
        };
        for index in 0..2 {
            let jobs = pool.jobs.clone();
            let stop = pool.stopping.clone();
            pool.workers.push(
                std::thread::Builder::new()
                    .name(format!("kokoro-loader-{index}"))
                    .spawn(move || {
                        loop {
                            let pending =
                                jobs.pending.lock().unwrap_or_else(|err| err.into_inner());
                            let mut pending = jobs
                                .wake
                                .wait_while(pending, |jobs| {
                                    jobs.is_empty() && !stop.load(Ordering::Acquire)
                                })
                                .unwrap_or_else(|err| err.into_inner());
                            if stop.load(Ordering::Acquire) {
                                break;
                            }
                            let job = pending.pop_front().expect("nonempty work queue");
                            drop(pending);
                            let Job {
                                source,
                                rate,
                                cancel,
                                result,
                                permit,
                            } = job;
                            let loaded = decode(source, rate, &cancel, &stop, permit);
                            let _ = result.send(loaded);
                        }
                    })?,
            );
        }
        Ok(pool)
    }

    pub fn budget(&self) -> std::sync::MutexGuard<'_, Budget> {
        self.accounting
            .budget
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }
    pub fn used_bytes(&self) -> usize {
        self.budget().used
    }
    pub fn set_limit(&self, bytes: usize) {
        self.budget().limit = bytes;
    }

    pub fn cancel(&self, cancel: &Arc<AtomicBool>) {
        cancel.store(true, Ordering::Release);
        self.jobs
            .pending
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .retain(|job| !Arc::ptr_eq(&job.cancel, cancel));
    }

    pub fn submit(
        &self,
        encoded_bytes: usize,
        make_source: impl FnOnce() -> StreamSource,
        rate: u32,
    ) -> Result<LoadTicket, AssetError> {
        let mut permit = Permit {
            accounting: self.accounting.clone(),
            bytes: 0,
        };
        // The caller has already reserved an outstanding job slot under the
        // registry lock. Only in-memory inputs require an encoded payload copy.
        permit.resize(encoded_bytes)?;
        let source = make_source();
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let job = Job {
            source,
            rate,
            cancel: cancel.clone(),
            result: sender,
            permit,
        };
        let mut pending = self
            .jobs
            .pending
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if pending.len() >= MAX_LOADS {
            return Err(DecodeError::Decode("asset load queue full".into()).into());
        }
        pending.push_back(job);
        self.jobs.wake.notify_one();
        Ok((receiver, cancel))
    }
}

impl Drop for AssetLoader {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        {
            let mut pending = self
                .jobs
                .pending
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            pending.clear();
            self.jobs.wake.notify_all();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn decode(
    source: StreamSource,
    rate: u32,
    cancel: &AtomicBool,
    stop: &AtomicBool,
    mut permit: Permit,
) -> Result<LoadedAudio, AssetError> {
    let mut decoder = StreamDecoder::open(&source, rate)?;
    let original_rate = decoder.source_sample_rate();
    let channels = decoder.channels();
    let encoded_bytes = permit.bytes;
    let mut planes = vec![Vec::<f32>::new(); channels as usize];
    let mut frames = 0usize;
    loop {
        if cancel.load(Ordering::Acquire) || stop.load(Ordering::Acquire) {
            return Err(DecodeError::Decode("asset load cancelled".into()).into());
        }
        let Some(chunk) = decoder.read_chunk(1024)? else {
            break;
        };
        frames = frames
            .checked_add(chunk.frames)
            .ok_or_else(|| DecodeError::Decode("asset too large".into()))?;
        // Reserve staging and final planar storage before growing either buffer.
        let bytes = frames
            .checked_mul(channels as usize * 8)
            .and_then(|bytes| bytes.checked_add(encoded_bytes))
            .ok_or_else(|| DecodeError::Decode("asset too large".into()))?;
        permit.resize(bytes)?;
        for (index, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(chunk.channel(index));
        }
    }
    let mut data = Vec::with_capacity(frames * channels as usize);
    for plane in &mut planes {
        data.append(plane);
    }
    drop(planes);
    drop(decoder);
    drop(source);
    permit.resize(data.len() * std::mem::size_of::<f32>())?;
    Ok(LoadedAudio {
        buffer: AudioBuffer::from_planar(channels, frames, data).into(),
        original_rate,
        permit,
    })
}
