//! Sequential integration check runner (`docs/external-integrations.md` §3.2–§3.3).

mod active;
mod config;

use std::sync::Arc;

use checklist_integration_edge::metrics::{IntegrationWorkKind, add_integration_queue_depth};
use checklist_store_integrations::{
    CheckRunCounts, CheckRunLinkResult, CheckRunRecord, CheckRunScopeKind, CheckRunState,
    CheckRunTrigger, IntegrationLinkRecord, IntegrationStore, LinkState,
};
use tokio::sync::Mutex;

use crate::admission::{AdmissionWaitCtx, WriteAdmissionGate, wait_until_admission_open};
use crate::error::RunnerError;
use crate::health::is_active_run_state;
use crate::link_exec::{LinkExecState, finalize_link_success};
use crate::processor::{CheckRunEvent, CheckRunEventSink, LinkItemProcessor, NoopEventSink};
use active::{ActiveRunSlot, run_counted_link};

pub use config::{
    DEFAULT_ADMISSION_POLL_INTERVAL, DEFAULT_MAX_PAGES_PER_LINK, DEFAULT_PAGE_LIMIT, EdgeExecutor,
    RunnerConfig,
};

struct ProgressUpdate<'a> {
    links_total: i32,
    links_done: i32,
    current_scope: Option<&'a str>,
    counts: CheckRunCounts,
}

/// Sequential check runner executing one link at a time over `integration_pool`
/// with write-admission cooperation, fault isolation, and scope-projected observer fan-out.
pub struct IntegrationCheckRunner {
    store: IntegrationStore,
    edge: Arc<dyn EdgeExecutor>,
    admission: Arc<dyn WriteAdmissionGate>,
    processor: Arc<dyn LinkItemProcessor>,
    events: Arc<dyn CheckRunEventSink>,
    config: RunnerConfig,
    run_lane: Arc<Mutex<()>>,
    active_run: ActiveRunSlot,
}

impl IntegrationCheckRunner {
    /// Construct a runner bound to `store`, `edge`, `admission`, and `processor`.
    pub fn new(
        store: IntegrationStore,
        edge: Arc<dyn EdgeExecutor>,
        admission: Arc<dyn WriteAdmissionGate>,
        processor: Arc<dyn LinkItemProcessor>,
    ) -> Self {
        Self {
            store,
            edge,
            admission,
            processor,
            events: Arc::new(NoopEventSink),
            config: RunnerConfig::default(),
            run_lane: Arc::new(Mutex::new(())),
            active_run: ActiveRunSlot::new(),
        }
    }

    /// Currently executing run ID in this runner process, if any.
    pub(crate) fn active_run_id(&self) -> Option<String> {
        self.active_run.current()
    }

    /// Try to acquire the single check-execution lane without blocking.
    ///
    /// While held, no `execute_run` task in this process can start or transition
    /// a check run to `running`, making immediate orphaned-run reclaim race-free.
    pub(crate) fn try_lock_run_lane(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.run_lane).try_lock_owned().ok()
    }

    /// Override runner paging and write-admission wait configuration.
    pub fn with_config(mut self, config: RunnerConfig) -> Self {
        self.config = config;
        self
    }

    /// Attach a non-blocking lifecycle event sink (e.g., to publish `"integration"` SSE wakes).
    pub fn with_event_sink(mut self, events: Arc<dyn CheckRunEventSink>) -> Self {
        self.events = events;
        self
    }

    pub(crate) fn store(&self) -> &IntegrationStore {
        &self.store
    }

    pub(crate) fn edge(&self) -> &dyn EdgeExecutor {
        self.edge.as_ref()
    }

    pub(crate) fn processor(&self) -> &dyn LinkItemProcessor {
        self.processor.as_ref()
    }

    pub(crate) const fn config(&self) -> RunnerConfig {
        self.config
    }

    /// Execute one admitted `integration_check_runs` row sequentially on the single check lane.
    ///
    /// Already-finished runs are returned untouched. On completion, every attached observer
    /// operation is settled with its authorized scope projection (§3.2).
    pub async fn execute_run(&self, run_id: &str) -> Result<CheckRunRecord, RunnerError> {
        let _queue_guard = QueueDepthGuard::enter();
        let _lane_guard = self.run_lane.lock().await;
        let _active_guard = self.active_run.enter(run_id);
        let run = self.store.get_check_run(run_id).await?;
        if !is_active_run_state(run.state) {
            return Ok(run);
        }
        self.wait_for_admission_gate(run_id, run.project_id.as_deref(), run.links_total, false)
            .await?;
        let links = self.load_links_for_run(&run).await?;
        let links_total = i32::try_from(links.len()).unwrap_or(i32::MAX);
        self.store
            .mark_check_run_running(run_id, links_total)
            .await?;
        self.events.on_event(CheckRunEvent::Running {
            run_id: run_id.to_owned(),
            project_id: run.project_id.clone(),
            links_total,
        });
        self.drive_links(&run, &links, links_total).await
    }

    async fn drive_links(
        &self,
        run: &CheckRunRecord,
        links: &[IntegrationLinkRecord],
        links_total: i32,
    ) -> Result<CheckRunRecord, RunnerError> {
        let mut counts = CheckRunCounts::default();
        let mut results = Vec::with_capacity(links.len());
        match self
            .run_links_and_complete(run, links, links_total, &mut counts, &mut results)
            .await
        {
            Ok(finished) => Ok(finished),
            Err(fatal) => self.abort_and_err(run, counts, &results, fatal).await,
        }
    }

    async fn run_links_and_complete(
        &self,
        run: &CheckRunRecord,
        links: &[IntegrationLinkRecord],
        links_total: i32,
        counts: &mut CheckRunCounts,
        results: &mut Vec<CheckRunLinkResult>,
    ) -> Result<CheckRunRecord, RunnerError> {
        let exec = LinkExecState {
            runner: self,
            run_id: &run.id,
            project_id: run.project_id.as_deref(),
            links_total,
        };
        let mut pending = Vec::new();
        for (idx, link) in links.iter().enumerate() {
            let ready = run_counted_link(&exec, link, counts, results).await?;
            pending.extend(ready.map(|tallies| (link, tallies)));
            let update = ProgressUpdate {
                links_total,
                links_done: i32::try_from(idx + 1).unwrap_or(i32::MAX),
                current_scope: Some(&link.external_scope),
                counts: *counts,
            };
            self.record_progress(run, &update, results).await?;
        }
        // Existing-ticket updates are coalesced across links. Until they commit,
        // retry from the previous watermark and rely on item idempotency.
        self.flush_processor(run, links_total).await?;
        for (link, tallies) in pending {
            finalize_link_success(&exec, link, &tallies).await?;
        }
        self.complete_run(run, links_total, *counts, results).await
    }

    async fn flush_processor(
        &self,
        run: &CheckRunRecord,
        links_total: i32,
    ) -> Result<(), RunnerError> {
        self.wait_for_write_admission(&run.id, run.project_id.as_deref(), links_total)
            .await?;
        self.processor.finish_run(&run.id).await
    }

    async fn record_progress(
        &self,
        run: &CheckRunRecord,
        update: &ProgressUpdate<'_>,
        results: &[CheckRunLinkResult],
    ) -> Result<(), RunnerError> {
        self.wait_for_write_admission(&run.id, run.project_id.as_deref(), update.links_total)
            .await?;
        self.store
            .update_check_run_progress(
                &run.id,
                update.links_done,
                update.current_scope,
                update.counts,
                results,
            )
            .await?;
        self.events.on_event(CheckRunEvent::Progress {
            run_id: run.id.clone(),
            project_id: run.project_id.clone(),
            links_done: update.links_done,
            current_scope: update.current_scope.map(str::to_owned),
            counts: update.counts,
        });
        Ok(())
    }

    async fn complete_run(
        &self,
        run: &CheckRunRecord,
        links_total: i32,
        counts: CheckRunCounts,
        results: &[CheckRunLinkResult],
    ) -> Result<CheckRunRecord, RunnerError> {
        self.wait_for_write_admission(&run.id, run.project_id.as_deref(), links_total)
            .await?;
        let succeeded = self.should_mark_succeeded(run, results).await?;
        let (finished, _settled) = self
            .store
            .finish_check_run(&run.id, succeeded, counts, results)
            .await?;
        self.events.on_event(CheckRunEvent::Finished {
            run_id: finished.id.clone(),
            project_id: finished.project_id.clone(),
            state: finished.state,
            counts,
        });
        Ok(finished)
    }

    async fn abort_and_err(
        &self,
        run: &CheckRunRecord,
        counts: CheckRunCounts,
        results: &[CheckRunLinkResult],
        fatal: RunnerError,
    ) -> Result<CheckRunRecord, RunnerError> {
        self.processor.discard_run(&run.id);
        let _ = self
            .store
            .finish_check_run(&run.id, false, counts, results)
            .await;
        self.events.on_event(CheckRunEvent::Finished {
            run_id: run.id.clone(),
            project_id: run.project_id.clone(),
            state: CheckRunState::Failed,
            counts,
        });
        Err(fatal)
    }

    async fn should_mark_succeeded(
        &self,
        run: &CheckRunRecord,
        results: &[CheckRunLinkResult],
    ) -> Result<bool, RunnerError> {
        let all_failed = !results.is_empty() && results.iter().all(|r| r.failed > 0);
        if run.trigger != CheckRunTrigger::Schedule || !all_failed {
            return Ok(true);
        }
        let observers = self.store.list_run_observers(&run.id).await?;
        Ok(!observers.is_empty())
    }

    async fn load_links_for_run(
        &self,
        run: &CheckRunRecord,
    ) -> Result<Vec<IntegrationLinkRecord>, RunnerError> {
        match (run.scope_kind, run.project_id.as_deref()) {
            (CheckRunScopeKind::Global, _) => Ok(self.store.list_active_links().await?),
            (CheckRunScopeKind::Project, Some(project_id)) => {
                let links = self.store.list_links_for_project(project_id).await?;
                Ok(links
                    .into_iter()
                    .filter(|l| l.state == LinkState::Active)
                    .collect())
            }
            (CheckRunScopeKind::Project, None) => Err(RunnerError::InvalidInput(
                "project check run missing project_id",
            )),
        }
    }

    pub(crate) async fn wait_for_write_admission(
        &self,
        run_id: &str,
        project_id: Option<&str>,
        links_total: i32,
    ) -> Result<(), RunnerError> {
        self.wait_for_admission_gate(run_id, project_id, links_total, true)
            .await
    }

    async fn wait_for_admission_gate(
        &self,
        run_id: &str,
        project_id: Option<&str>,
        links_total: i32,
        resume_to_running: bool,
    ) -> Result<(), RunnerError> {
        let ctx = AdmissionWaitCtx {
            store: &self.store,
            gate: self.admission.as_ref(),
            events: self.events.as_ref(),
            run_id,
            project_id,
            links_total,
            resume_to_running,
            poll_interval: self.config.admission_poll_interval,
            max_wait: self.config.max_admission_wait,
        };
        wait_until_admission_open(&ctx).await
    }
}

struct QueueDepthGuard;

impl QueueDepthGuard {
    fn enter() -> Self {
        add_integration_queue_depth(IntegrationWorkKind::Intake, 1);
        Self
    }
}

impl Drop for QueueDepthGuard {
    fn drop(&mut self) {
        add_integration_queue_depth(IntegrationWorkKind::Intake, -1);
    }
}
