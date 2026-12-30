//! External issue check scheduler, sequential check runner, and diagnostics
//! projection (`docs/external-integrations.md` §§2.1 #5–#6, §3, §8).
//!
//! All database work flows through `checklist-store-integrations` over the
//! dedicated 4-connection `integration_pool`, holding zero DB locks during
//! outbound `checklist-integration-edge` calls.

pub mod admission;
pub mod admit;
pub mod composite;
pub mod diagnostics;
mod diagnostics_hook;
pub mod error;
mod event_sink;
mod health;
mod link_exec;
mod object_storage;
pub mod processor;
pub mod runner;
pub mod schedule;
pub mod server_hook;
mod snapshot_store;

pub use admission::{
    PrimaryWriteAdmissionGate, RunnerFuture, WriteAdmissionGate, WriteAdmissionStatus,
};
pub use admit::{CheckScope, CheckStartAccepted, CheckStartRequest, start_or_join_check};
pub use composite::CompositeLinkProcessor;
pub use diagnostics::{
    DiagnosticCheckRun, DiagnosticLinkStatus, DiagnosticsInput, IntegrationDiagnostics,
    build_integration_diagnostics,
};
pub use diagnostics_hook::{DIAGNOSTICS_HOOK, DiagnosticsHook};
pub use error::RunnerError;
pub use health::classify_edge_error;
pub use object_storage::{ManagedObjectBackend, ObjectBackendFuture, build_managed_stores};
pub use processor::{
    CheckRunEvent, CheckRunEventSink, HandoffCollector, ItemProcessOutcome, LinkItemProcessor,
    NoopEventSink, RetrievedItemHandoff,
};
pub use runner::{EdgeExecutor, IntegrationCheckRunner, RunnerConfig};
pub use schedule::{
    FAILED_AUTO_CHECK_RETRY_SECONDS, MAX_CHECK_INTERVAL_HOURS, MIN_CHECK_INTERVAL_HOURS,
    SERVICE_INTEGRATION_CHECK_PRINCIPAL, ScheduleEvaluation, ScheduleSkipReason,
    ScheduledCheckOutcome, compute_next_automatic_run_at, evaluate_global_schedule,
    has_active_link_with_active_connection, maybe_enqueue_scheduled_global_check,
};
pub use server_hook::{
    AccessPassRunner, ENV_EDGE_CA_FILE, ENV_EDGE_SECRET_FILE, ENV_EDGE_URL, IntegrationRuntime,
    MaintenanceTickReport, OnAccessTrigger, configure_runtime_hooks, is_excluded_access_path,
    run_access_pass, runtime_for_store,
};
