//! Pluggable per-item handoff processor (implemented by `CL-748` intake and
//! `CL-750` activity notes) and check-run lifecycle event sink.

use std::sync::Mutex;

use checklist_integration_core::ExternalItem;
use checklist_store_integrations::{
    CheckRunCounts, CheckRunState, CheckRunWaitReason, ExternalItemRecord, IntegrationLinkRecord,
};

use crate::admission::RunnerFuture;
use crate::error::RunnerError;

/// Classification returned by `LinkItemProcessor::handle_item` for check-run accounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ItemProcessOutcome {
    /// Item was accepted as a new intake item (`counts.new += 1`).
    New,
    /// Item was skipped, deduplicated, or processed as an existing-item activity update.
    Skipped,
    /// Item was deferred to a later check run due to `per_run_cap` (`counts.carried_over += 1`).
    CarriedOver,
}

/// Complete retrieved item handed off to `LinkItemProcessor` after the edge fetch completes.
#[derive(Clone, Debug)]
pub struct RetrievedItemHandoff {
    pub run_id: String,
    pub link: IntegrationLinkRecord,
    pub item: ExternalItem,
    pub existing: Option<ExternalItemRecord>,
    /// True when the item is eligible for new Draft ticket intake (`CL-748`);
    /// false when it is an activity update on an already-linked item (`CL-750`).
    pub is_new_candidate: bool,
}

/// Pluggable downstream handler invoked inside the runner's short write step
/// after network I/O finishes with zero database locks held.
pub trait LinkItemProcessor: Send + Sync {
    /// Process one retrieved external item and return its check-run count disposition.
    fn handle_item<'a>(
        &'a self,
        handoff: RetrievedItemHandoff,
    ) -> RunnerFuture<'a, Result<ItemProcessOutcome, RunnerError>>;

    /// Flush any buffered per-run work (e.g. coalesced per-ticket activity notes)
    /// after all links in `run_id` finish and before `finish_check_run`.
    fn finish_run<'a>(&'a self, _run_id: &'a str) -> RunnerFuture<'a, Result<(), RunnerError>> {
        Box::pin(async { Ok(()) })
    }

    /// Discard buffered per-run state when a check run aborts early.
    fn discard_run(&self, _run_id: &str) {}
}

/// Default `CL-747` handoff collector that records retrieved items for intake
/// without creating tickets directly (ticket creation belongs to `CL-748`).
#[derive(Debug, Default)]
pub struct HandoffCollector {
    handoffs: Mutex<Vec<RetrievedItemHandoff>>,
}

impl HandoffCollector {
    /// Create an empty handoff collector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of collected handoffs currently stored.
    pub fn len(&self) -> usize {
        let guard = self
            .handoffs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.len()
    }

    /// True when no handoffs have been collected.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl LinkItemProcessor for HandoffCollector {
    fn handle_item<'a>(
        &'a self,
        handoff: RetrievedItemHandoff,
    ) -> RunnerFuture<'a, Result<ItemProcessOutcome, RunnerError>> {
        let outcome = if handoff.is_new_candidate {
            ItemProcessOutcome::New
        } else {
            ItemProcessOutcome::Skipped
        };
        let mut guard = self
            .handoffs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push(handoff);
        Box::pin(async move { Ok(outcome) })
    }
}

/// Non-blocking lifecycle notifications emitted by `IntegrationCheckRunner`
/// so callers (such as `checklist-server`) can publish `"integration"` SSE wakes (§3.3 #3, §7.4).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CheckRunEvent {
    Running {
        run_id: String,
        project_id: Option<String>,
        links_total: i32,
    },
    Waiting {
        run_id: String,
        project_id: Option<String>,
        reason: CheckRunWaitReason,
    },
    Progress {
        run_id: String,
        project_id: Option<String>,
        links_done: i32,
        current_scope: Option<String>,
        counts: CheckRunCounts,
    },
    Finished {
        run_id: String,
        project_id: Option<String>,
        state: CheckRunState,
        counts: CheckRunCounts,
    },
}

/// Sink notified on check-run state transitions and per-link progress updates.
pub trait CheckRunEventSink: Send + Sync {
    /// Handle one check-run lifecycle event without blocking.
    fn on_event(&self, event: CheckRunEvent);
}

/// Default no-op event sink.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopEventSink;

impl CheckRunEventSink for NoopEventSink {
    fn on_event(&self, _event: CheckRunEvent) {}
}
