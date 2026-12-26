//! Edge execution trait and runner configuration (`docs/external-integrations.md` §3.3).

use std::time::Duration;

use checklist_integration_edge::{
    EdgeClientError, EdgeExecuteRequest, EdgeExecuteResponse, IntegrationEdgeClient,
};

use crate::admission::RunnerFuture;

/// Default items requested per `list_changed_items` page.
pub const DEFAULT_PAGE_LIMIT: u32 = 50;
/// Maximum pages fetched per link during one check run.
pub const DEFAULT_MAX_PAGES_PER_LINK: usize = 100;
/// Default interval between write-admission re-checks while waiting.
pub const DEFAULT_ADMISSION_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Abstracted `checklist-integration-edge` execution surface (implemented by `IntegrationEdgeClient`).
pub trait EdgeExecutor: Send + Sync {
    /// Execute one leased provider operation against `checklist-integration-edge`.
    fn execute<'a>(
        &'a self,
        request: &'a EdgeExecuteRequest,
    ) -> RunnerFuture<'a, Result<EdgeExecuteResponse, EdgeClientError>>;
}

impl EdgeExecutor for IntegrationEdgeClient {
    fn execute<'a>(
        &'a self,
        request: &'a EdgeExecuteRequest,
    ) -> RunnerFuture<'a, Result<EdgeExecuteResponse, EdgeClientError>> {
        Box::pin(IntegrationEdgeClient::execute(self, request))
    }
}

/// Tuning knobs for `IntegrationCheckRunner`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunnerConfig {
    pub page_limit: u32,
    pub max_pages_per_link: usize,
    pub admission_poll_interval: Duration,
    pub max_admission_wait: Option<Duration>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            page_limit: DEFAULT_PAGE_LIMIT,
            max_pages_per_link: DEFAULT_MAX_PAGES_PER_LINK,
            admission_poll_interval: DEFAULT_ADMISSION_POLL_INTERVAL,
            max_admission_wait: None,
        }
    }
}
