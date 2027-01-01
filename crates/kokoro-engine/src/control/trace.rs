//! The renderer owns both producers. One host-side dispatcher merges their
//! sequence numbers and copies records to bounded, independently drained queues.
use super::*;
use crate::{VoiceEventKind, VoiceTrace};
use rtrb::RingBuffer;

const MAX_READERS: usize = 8;
pub const MAX_TRACE_CAPACITY: usize = 65_536;
const DETAIL_CAPACITY: usize = 256;
const POLL_BATCH: usize = 64;

pub(crate) struct TraceWriter {
    basic: Producer<VoiceTrace>,
    detail: Producer<VoiceTrace>,
    sequence: u64,
}

impl TraceWriter {
    pub(crate) fn push(&mut self, mut row: VoiceTrace, shared: &EngineShared) {
        use VoiceEventKind::*;
        self.sequence = self.sequence.wrapping_add(1);
        row.sequence = self.sequence;
        let (producer, dropped) = match row.event.kind {
            StreamWaiting | StreamStarved | StreamReady | StreamWaitCancelled | RouteMuted
            | RouteRestored => (&mut self.detail, &shared.dropped_details),
            _ => (&mut self.basic, &shared.dropped_notifications),
        };
        if producer.push(row).is_err() {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Bounds apply independently to basic events and optional detail records.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TraceStats {
    pub pending: usize,
    pub dropped: u64,
    pub dropped_details: u64,
    pub capacity: usize,
    pub detail_capacity: usize,
}

struct Reader {
    basic: VecDeque<VoiceTrace>,
    detail: VecDeque<VoiceTrace>,
    // Exclude records already queued before subscription, even if dispatch
    // hasn't run yet. Only the host reads either producer's published tail.
    skip: [usize; 2],
    stats: TraceStats,
}

impl Reader {
    fn new(capacity: usize, skip: [usize; 2]) -> Self {
        Self {
            basic: VecDeque::new(),
            detail: VecDeque::new(),
            skip,
            stats: TraceStats {
                capacity,
                detail_capacity: capacity.min(DETAIL_CAPACITY),
                ..Default::default()
            },
        }
    }

    fn push(&mut self, row: VoiceTrace, detail: bool) {
        let skip = &mut self.skip[usize::from(detail)];
        if *skip != 0 {
            *skip -= 1;
            return;
        }
        let (buffer, limit, dropped) = if detail {
            (
                &mut self.detail,
                self.stats.detail_capacity,
                &mut self.stats.dropped_details,
            )
        } else {
            (
                &mut self.basic,
                self.stats.capacity,
                &mut self.stats.dropped,
            )
        };
        if buffer.len() == limit {
            *dropped = dropped.saturating_add(1);
        } else {
            buffer.push_back(row);
            self.stats.pending += 1;
        }
    }

    fn front(&self) -> Option<&VoiceTrace> {
        if detail_first(self.basic.front(), self.detail.front()) {
            self.detail.front()
        } else {
            self.basic.front()
        }
    }

    fn snapshot(&self, limit: usize) -> Vec<VoiceTrace> {
        let mut basic = self.basic.iter().peekable();
        let mut detail = self.detail.iter().peekable();
        std::iter::from_fn(|| {
            if detail_first(basic.peek().copied(), detail.peek().copied()) {
                detail.next()
            } else {
                basic.next()
            }
        })
        .take(limit)
        .copied()
        .collect()
    }

    fn pop(&mut self) -> Option<VoiceTrace> {
        let row = if detail_first(self.basic.front(), self.detail.front()) {
            self.detail.pop_front()
        } else {
            self.basic.pop_front()
        }?;
        self.stats.pending -= 1;
        Some(row)
    }
}

fn detail_first(basic: Option<&VoiceTrace>, detail: Option<&VoiceTrace>) -> bool {
    detail.is_some_and(|d| basic.is_none_or(|b| d.sequence < b.sequence))
}

pub(crate) struct TraceHub {
    basic: Consumer<VoiceTrace>,
    detail: Consumer<VoiceTrace>,
    game: Reader,
    readers: HashMap<u64, Reader>,
}

pub(crate) fn trace_queues(capacity: usize) -> (TraceWriter, TraceHub) {
    let (basic, events) = RingBuffer::new(capacity);
    let (detail, details) = RingBuffer::new(capacity.min(DETAIL_CAPACITY));
    (
        TraceWriter {
            basic,
            detail,
            sequence: 0,
        },
        TraceHub {
            basic: events,
            detail: details,
            game: Reader::new(capacity, [0; 2]),
            readers: HashMap::new(),
        },
    )
}

impl TraceHub {
    #[cfg(test)]
    pub(super) fn slots(&self) -> usize {
        self.basic.slots() + self.detail.slots()
    }

    fn dispatch(&mut self, budget: usize) -> usize {
        let mut count = 0;
        while count < budget {
            // If basic looked empty, a newly visible detail can have an earlier
            // basic event. Re-read after observing the detail's release.
            let mut basic = self.basic.peek().ok();
            let detail = self.detail.peek().ok();
            if basic.is_none() && detail.is_some() {
                basic = self.basic.peek().ok();
            }
            let detailed = detail_first(basic, detail);
            let row = if detailed {
                self.detail.pop()
            } else if basic.is_some() {
                self.basic.pop()
            } else {
                break;
            };
            let Ok(row) = row else { break };
            self.game.push(row, detailed);
            for reader in self.readers.values_mut() {
                reader.push(row, detailed);
            }
            count += 1;
        }
        count
    }
}

impl EngineControl {
    fn traces(&self) -> std::sync::MutexGuard<'_, TraceHub> {
        self.inner
            .notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Fan out at most `budget` records. No user code, formatting or I/O runs
    /// under the dispatcher lock. Rendering and maintenance never take it.
    pub fn dispatch_traces(&self, budget: usize) -> usize {
        self.traces().dispatch(budget)
    }

    /// Game cursor. All three game polling methods share only this cursor.
    pub fn poll_voice_trace(&self) -> Option<VoiceTrace> {
        let mut hub = self.traces();
        if hub.game.stats.pending == 0 {
            hub.dispatch(POLL_BATCH);
        }
        hub.game.pop()
    }

    /// Subscribe from now on. Up to eight host readers, each with its own
    /// basic capacity and up to 256 additional detailed records. Release with
    /// [Self::unsubscribe_trace]. IDs are unique across engine sessions.
    pub fn subscribe_trace(&self, capacity: usize) -> EngineResult<u64> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if !(1..=MAX_TRACE_CAPACITY).contains(&capacity) {
            return Err(EngineError::InvalidValue("trace capacity"));
        }
        let mut hub = self.traces();
        if hub.readers.len() >= MAX_READERS {
            return Err(EngineError::CapacityExceeded("trace subscribers"));
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let skip = [hub.basic.slots(), hub.detail.slots()];
        hub.readers.insert(id, Reader::new(capacity, skip));
        Ok(id)
    }

    /// Drain already distributed records. Call [Self::dispatch_traces] first
    /// if the game isn't polling. The returned batch owns all of its data.
    pub fn read_trace(&self, id: u64, limit: usize) -> Option<Vec<VoiceTrace>> {
        let mut hub = self.traces();
        let reader = hub.readers.get_mut(&id)?;
        Some(std::iter::from_fn(|| reader.pop()).take(limit).collect())
    }

    /// Snapshot a subscription, then write and flush outside the lock. Only
    /// acknowledge this prefix on success. Use a single consumer per ID and
    /// retry a failed write with a new file, which may have a partial prefix.
    pub fn write_trace_jsonl(
        &self,
        id: u64,
        limit: usize,
        mut out: impl std::io::Write,
    ) -> std::io::Result<usize> {
        let rows = self
            .traces()
            .readers
            .get(&id)
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "unknown trace subscription")
            })?
            .snapshot(limit);
        for row in &rows {
            row.write_json_line(&mut out)?;
        }
        out.flush()?;
        if let Some(last) = rows.last()
            && let Some(reader) = self.traces().readers.get_mut(&id)
        {
            while reader
                .front()
                .is_some_and(|row| row.sequence <= last.sequence)
            {
                reader.pop();
            }
        }
        Ok(rows.len())
    }

    pub fn unsubscribe_trace(&self, id: u64) -> bool {
        self.traces().readers.remove(&id).is_some()
    }

    /// ID zero selects the always available game cursor.
    pub fn trace_stats(&self, id: u64) -> Option<TraceStats> {
        let hub = self.traces();
        if id == 0 {
            Some(hub.game.stats)
        } else {
            hub.readers.get(&id).map(|r| r.stats)
        }
    }
}
