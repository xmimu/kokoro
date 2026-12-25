//! Versioned low-frequency logic plan and its lock-free handover mailbox.
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use kokoro_types::{EventInstanceId, VoiceHandle};

/// One low-frequency decision for a live instance. The generation ties the
/// entry to the original submission so a recycled handle or a stopped
/// instance can never match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LogicPlanEntry {
    pub instance: EventInstanceId,
    pub generation: u64,
    pub handle: VoiceHandle,
    pub priority: u8,
    pub effective_at: u64,
}

/// Control-side staging plan. Only control threads mutate it while holding
/// the mailbox's control mutex.
#[derive(Debug, Default)]
pub(crate) struct LogicPlan {
    pub version: u64,
    pub sample: u64,
    pub object_version: u64,
    pub route_version: u64,
    pub complete: bool,
    pub entries: Vec<LogicPlanEntry>,
}

struct BankEntry {
    instance: AtomicU64,
    generation: AtomicU64,
    handle: AtomicU64,
    priority: AtomicU8,
    effective_at: AtomicU64,
}

impl BankEntry {
    fn new() -> Self {
        Self {
            instance: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            handle: AtomicU64::new(0),
            priority: AtomicU8::new(0),
            effective_at: AtomicU64::new(0),
        }
    }

    fn write(&self, entry: &LogicPlanEntry) {
        self.instance.store(entry.instance.0, Ordering::Relaxed);
        self.generation.store(entry.generation, Ordering::Relaxed);
        self.handle.store(entry.handle.raw(), Ordering::Relaxed);
        self.priority.store(entry.priority, Ordering::Relaxed);
        self.effective_at
            .store(entry.effective_at, Ordering::Relaxed);
    }

    fn read(&self) -> LogicPlanEntry {
        LogicPlanEntry {
            instance: EventInstanceId(self.instance.load(Ordering::Relaxed)),
            generation: self.generation.load(Ordering::Relaxed),
            handle: VoiceHandle(self.handle.load(Ordering::Relaxed)),
            priority: self.priority.load(Ordering::Relaxed),
            effective_at: self.effective_at.load(Ordering::Relaxed),
        }
    }
}

struct Bank {
    version: AtomicU64,
    object_version: AtomicU64,
    route_version: AtomicU64,
    complete: AtomicBool,
    len: AtomicUsize,
    entries: Vec<BankEntry>,
}

impl Bank {
    fn new(capacity: usize) -> Self {
        Self {
            version: AtomicU64::new(0),
            object_version: AtomicU64::new(0),
            route_version: AtomicU64::new(0),
            complete: AtomicBool::new(false),
            len: AtomicUsize::new(0),
            entries: (0..capacity).map(|_| BankEntry::new()).collect(),
        }
    }

    fn write(&self, plan: &LogicPlan, version: u64) {
        let len = plan.entries.len().min(self.entries.len());
        for (slot, entry) in self.entries.iter().zip(plan.entries.iter()).take(len) {
            slot.write(entry);
        }
        self.version.store(version, Ordering::Relaxed);
        self.object_version
            .store(plan.object_version, Ordering::Relaxed);
        self.route_version
            .store(plan.route_version, Ordering::Relaxed);
        self.complete.store(plan.complete, Ordering::Relaxed);
        self.len.store(len, Ordering::Relaxed);
    }
}

const SLOT_MASK: u8 = 0x03;
const FRESH: u8 = 0x40;

fn slot(state: u8, shift: u8) -> usize {
    ((state >> shift) & SLOT_MASK) as usize
}

fn encode(back: usize, middle: usize, front: usize, fresh: bool) -> u8 {
    let fresh = if fresh { FRESH } else { 0 };
    (back as u8) | ((middle as u8) << 2) | ((front as u8) << 4) | fresh
}

/// Triple-buffered plan handover. Control writers serialize on a control-only
/// mutex and stage into a back bank; the renderer reads a published bank
/// through atomics only. Publishing and acquiring swap bank ownership through
/// one atomic compare-exchange, so the render thread never waits on or wakes
/// a control thread and allocates nothing.
pub(crate) struct LogicPlanMailbox {
    control_lock: Mutex<()>,
    staging: Mutex<LogicPlan>,
    banks: [Bank; 3],
    state: AtomicU8,
    latest_version: AtomicU64,
}

pub(crate) struct LogicPlanWriter<'a> {
    mailbox: &'a LogicPlanMailbox,
    plan: MutexGuard<'a, LogicPlan>,
    _lock: MutexGuard<'a, ()>,
}

impl LogicPlanWriter<'_> {
    pub(crate) fn publish(self, version: u64) {
        let mailbox = self.mailbox;
        let mut old = mailbox.state.load(Ordering::Acquire);
        loop {
            let back = slot(old, 0);
            let middle = slot(old, 2);
            let front = slot(old, 4);
            mailbox.banks[back].write(&self.plan, version);
            let new = encode(middle, back, front, true);
            match mailbox
                .state
                .compare_exchange_weak(old, new, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => old = actual,
            }
        }
        mailbox.latest_version.store(version, Ordering::Release);
    }
}

impl Deref for LogicPlanWriter<'_> {
    type Target = LogicPlan;

    fn deref(&self) -> &LogicPlan {
        &self.plan
    }
}

impl DerefMut for LogicPlanWriter<'_> {
    fn deref_mut(&mut self) -> &mut LogicPlan {
        &mut self.plan
    }
}

pub(crate) struct LogicPlanReader<'a> {
    bank: &'a Bank,
}

impl LogicPlanReader<'_> {
    pub(crate) fn version(&self) -> u64 {
        self.bank.version.load(Ordering::Relaxed)
    }

    pub(crate) fn object_version(&self) -> u64 {
        self.bank.object_version.load(Ordering::Relaxed)
    }

    pub(crate) fn route_version(&self) -> u64 {
        self.bank.route_version.load(Ordering::Relaxed)
    }

    pub(crate) fn complete(&self) -> bool {
        self.bank.complete.load(Ordering::Relaxed)
    }

    pub(crate) fn len(&self) -> usize {
        self.bank.len.load(Ordering::Relaxed)
    }

    pub(crate) fn entry(&self, index: usize) -> Option<LogicPlanEntry> {
        self.bank
            .entries
            .get(index)
            .filter(|_| index < self.len())
            .map(BankEntry::read)
    }
}

impl LogicPlanMailbox {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            control_lock: Mutex::new(()),
            staging: Mutex::new(LogicPlan {
                entries: Vec::with_capacity(capacity),
                ..LogicPlan::default()
            }),
            banks: std::array::from_fn(|_| Bank::new(capacity)),
            state: AtomicU8::new(encode(0, 1, 2, false)),
            latest_version: AtomicU64::new(0),
        }
    }

    pub(crate) fn latest_version(&self) -> u64 {
        self.latest_version.load(Ordering::Acquire)
    }

    pub(crate) fn lock_control(&self) -> LogicPlanWriter<'_> {
        let lock = self
            .control_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let plan = self
            .staging
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        LogicPlanWriter {
            mailbox: self,
            plan,
            _lock: lock,
        }
    }

    /// Non-blocking audio-thread read of the newest published plan. If a newer
    /// plan is waiting it is swapped to the front bank; otherwise the current
    /// front plan is returned so a failed validation can be retried next block.
    /// A writer in progress leaves the previous complete plan available.
    pub(crate) fn read_render(&self) -> LogicPlanReader<'_> {
        let mut old = self.state.load(Ordering::Acquire);
        loop {
            let front = slot(old, 4);
            if old & FRESH == 0 {
                return LogicPlanReader {
                    bank: &self.banks[front],
                };
            }
            let back = slot(old, 0);
            let middle = slot(old, 2);
            let new = encode(back, front, middle, false);
            match self
                .state
                .compare_exchange_weak(old, new, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    return LogicPlanReader {
                        bank: &self.banks[middle],
                    };
                }
                Err(actual) => old = actual,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpublished_plan_does_not_replace_the_previous_one() {
        let mailbox = LogicPlanMailbox::new(4);
        {
            let mut plan = mailbox.lock_control();
            plan.version = 1;
            plan.entries.push(LogicPlanEntry {
                instance: EventInstanceId(1),
                generation: 1,
                handle: VoiceHandle(1),
                priority: 10,
                effective_at: 0,
            });
            plan.publish(1);
        }
        let mut writer = mailbox.lock_control();
        writer.version = 2;
        writer.entries[0].priority = 90;
        // Writer holds the back bank but has not published yet.
        let reader = mailbox.read_render();
        assert_eq!(reader.version(), 1);
        assert_eq!(reader.entry(0).unwrap().priority, 10);
        assert_eq!(mailbox.latest_version(), 1);
        writer.publish(2);
        let reader = mailbox.read_render();
        assert_eq!(reader.version(), 2);
        assert_eq!(reader.entry(0).unwrap().priority, 90);
        assert_eq!(mailbox.latest_version(), 2);
        assert_eq!(mailbox.read_render().version(), 2);
    }

    #[test]
    fn consecutive_publishes_coalesce_to_the_newest_plan() {
        let mailbox = LogicPlanMailbox::new(4);
        for version in 1..=3 {
            let mut plan = mailbox.lock_control();
            plan.version = version;
            plan.publish(version);
        }
        let reader = mailbox.read_render();
        assert_eq!(reader.version(), 3);
    }
}
