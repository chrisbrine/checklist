//! Active-run tracking and per-link execution counter aggregation for `IntegrationCheckRunner`.

use std::sync::{Arc, Mutex as StdMutex};

use checklist_store_integrations::{CheckRunCounts, CheckRunLinkResult, IntegrationLinkRecord};

use crate::error::RunnerError;
use crate::link_exec::{LinkExecState, LinkTallies, execute_single_link, link_result};

pub(super) struct ActiveRunSlot {
    slot: Arc<StdMutex<Option<String>>>,
}

impl ActiveRunSlot {
    pub(super) fn new() -> Self {
        Self {
            slot: Arc::new(StdMutex::new(None)),
        }
    }

    pub(super) fn current(&self) -> Option<String> {
        self.slot.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub(super) fn enter(&self, run_id: &str) -> ActiveRunGuard {
        let mut guard = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(run_id.to_owned());
        ActiveRunGuard {
            slot: Arc::clone(&self.slot),
        }
    }
}

pub(super) struct ActiveRunGuard {
    slot: Arc<StdMutex<Option<String>>>,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        let mut guard = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }
}

pub(super) async fn run_counted_link(
    exec: &LinkExecState<'_>,
    link: &IntegrationLinkRecord,
    counts: &mut CheckRunCounts,
    results: &mut Vec<CheckRunLinkResult>,
) -> Result<Option<LinkTallies>, RunnerError> {
    let mut tallies = LinkTallies::default();
    let outcome = execute_single_link(exec, link, &mut tallies).await;
    let (receipt, failure) = match outcome {
        Ok(receipt) => (receipt, None),
        Err(error) => {
            let mut partial = link_result(link, &tallies, None);
            partial.failed = 1;
            (partial, Some(error))
        }
    };
    let ready = (receipt.failed == 0).then_some(tallies);
    counts.new += receipt.new;
    counts.skipped += receipt.skipped;
    counts.carried_over += receipt.carried_over;
    counts.failed += receipt.failed;
    results.push(receipt);
    failure.map_or(Ok(ready), Err)
}
