use super::engine::ReceiptScan;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The time of one slice of the search. A worker pass runs up to five and then defers the job.
const SLICE: Duration = Duration::from_millis(750);
/// A finished search that waited longer starts again. One that nobody used for so long may go.
const FRESH: Duration = Duration::from_secs(15 * 60);
/// The most searches in memory.
const KEPT: usize = 8;

/// The receipt searches of the deletions that this process works on. Another worker or a restart
/// finds none here and reads the receipts again, so losing one costs only time.
pub(super) struct ReceiptScans {
    slice: Duration,
    fresh: Duration,
    kept: Mutex<Kept>,
}

/// Each search with the time of its last use.
type Kept = HashMap<Uuid, (Instant, Arc<ReceiptScan>)>;

impl Default for ReceiptScans {
    fn default() -> Self {
        Self::new(SLICE, FRESH)
    }
}

impl ReceiptScans {
    #[cfg(feature = "difftest-fixture")]
    pub(super) fn with_slice(slice: Duration) -> Self {
        Self::new(slice, FRESH)
    }

    fn new(slice: Duration, fresh: Duration) -> Self {
        Self {
            slice,
            fresh,
            kept: Mutex::default(),
        }
    }

    pub(super) fn of(&self, operation: Uuid) -> ReceiptScan {
        let kept = self.kept().get(&operation).map(|(_, scan)| scan.clone());
        kept.map_or_else(
            || ReceiptScan::new(self.slice, self.fresh),
            Arc::unwrap_or_clone,
        )
    }

    /// Keep `scan` for the next turn of its deletion. A full memory drops the search that nobody
    /// used for the longest time, if that is longer than `fresh`. Otherwise the new one is not
    /// kept: the others finish first and make room, so some deletion always ends.
    pub(super) fn keep(&self, operation: Uuid, scan: &Arc<ReceiptScan>) {
        let mut kept = self.kept();
        let full = kept.len() >= KEPT && !kept.contains_key(&operation);
        let unused = idle(&kept, self.fresh).filter(|_| full);
        if full && unused.is_none() {
            return;
        }
        if let Some(unused) = unused {
            kept.remove(&unused);
        }
        kept.insert(operation, (Instant::now(), scan.clone()));
    }

    pub(super) fn forget(&self, operation: Uuid) {
        self.kept().remove(&operation);
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The search that nobody used for the longest time, if that is longer than `fresh`.
fn idle(kept: &Kept, fresh: Duration) -> Option<Uuid> {
    let (operation, (used, _)) = kept.iter().min_by_key(|(_, (used, _))| *used)?;
    (used.elapsed() > fresh).then_some(*operation)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    fn keep_all(scans: &ReceiptScans, operations: &[Uuid]) {
        let scan = Arc::new(ReceiptScan::new(Duration::ZERO, HOUR));
        operations.iter().for_each(|id| scans.keep(*id, &scan));
    }

    fn kept(scans: &ReceiptScans, operations: &[Uuid]) -> Vec<bool> {
        let kept = scans.kept();
        operations.iter().map(|id| kept.contains_key(id)).collect()
    }

    #[test]
    fn a_new_search_never_drops_one_that_goes_on() {
        let scans = ReceiptScans::new(Duration::ZERO, HOUR);
        let operations: Vec<Uuid> = (0..=KEPT).map(|_| Uuid::new_v4()).collect();
        let (first, last) = operations.split_at(KEPT);
        keep_all(&scans, first);
        keep_all(&scans, last);
        assert_eq!(kept(&scans, first), [true; KEPT]);
        assert_eq!(kept(&scans, last), [false]);
        // The next turn of a kept search keeps it, and the end of one makes room.
        keep_all(&scans, first);
        scans.forget(first[0]);
        keep_all(&scans, last);
        assert_eq!(kept(&scans, last), [true]);
        assert_eq!(kept(&scans, &first[1..]), [true; KEPT - 1]);
    }

    #[test]
    fn a_full_memory_drops_only_the_search_that_was_idle_longest() {
        let scans = ReceiptScans::new(Duration::ZERO, Duration::ZERO);
        let operations: Vec<Uuid> = (0..=KEPT).map(|_| Uuid::new_v4()).collect();
        keep_all(&scans, &operations[..KEPT]);
        // The first one was used again, so the second one is idle longest.
        keep_all(&scans, &operations[..1]);
        std::thread::sleep(Duration::from_millis(2));
        keep_all(&scans, &operations[KEPT..]);
        let mut expected = [true; KEPT + 1];
        expected[1] = false;
        assert_eq!(kept(&scans, &operations), expected);
    }
}
