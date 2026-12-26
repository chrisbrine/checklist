//! On-demand check admission and join-in-flight coordination
//! (`docs/external-integrations.md` §3.2).

use checklist_store_integrations::{
    CheckRunScopeKind, CheckRunState, CheckRunTrigger, IntegrationStore, StartCheckRunInput,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::RunnerError;

/// Target scope of an on-demand or webhook-nudged check request (§3.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CheckScope {
    Global,
    Project(String),
}

impl CheckScope {
    /// Wire `scope_kind` matching `checklist.integration_check_runs`.
    pub const fn scope_kind(&self) -> CheckRunScopeKind {
        match self {
            Self::Global => CheckRunScopeKind::Global,
            Self::Project(_) => CheckRunScopeKind::Project,
        }
    }

    /// Target project ID for per-project checks, or `None` for global checks.
    pub fn project_id(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Project(id) => Some(id.as_str()),
        }
    }
}

/// Request to start a new check run or join an overlapping active run (§3.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckStartRequest {
    pub scope: CheckScope,
    pub trigger: CheckRunTrigger,
    pub triggered_by: String,
    pub observer_operation_id: Option<Uuid>,
}

/// Accepted response returned to callers after admitting or joining a check run (§3.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CheckStartAccepted {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<Uuid>,
    pub scope_kind: CheckRunScopeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub state: CheckRunState,
    pub joined: bool,
}

/// Admit a global or per-project check run, joining an eligible in-flight run
/// with the caller's own principal- and scope-owned observer operation (§3.2).
pub async fn start_or_join_check(
    store: &IntegrationStore,
    request: &CheckStartRequest,
) -> Result<CheckStartAccepted, RunnerError> {
    validate_request(request)?;
    let input = StartCheckRunInput {
        scope_kind: request.scope.scope_kind(),
        project_id: request.scope.project_id().map(str::to_owned),
        trigger: request.trigger,
        triggered_by: request.triggered_by.trim().to_owned(),
        observer_operation_id: request.observer_operation_id,
    };
    let outcome = store.start_or_join_check_run(&input).await?;
    Ok(CheckStartAccepted {
        run_id: outcome.run.id,
        operation_id: outcome.observer.map(|obs| obs.operation_id),
        scope_kind: request.scope.scope_kind(),
        project_id: request.scope.project_id().map(str::to_owned),
        state: outcome.run.state,
        joined: outcome.joined,
    })
}

fn validate_request(request: &CheckStartRequest) -> Result<(), RunnerError> {
    if request.triggered_by.trim().is_empty() {
        return Err(RunnerError::InvalidInput("triggered_by must be non-empty"));
    }
    if let CheckScope::Project(project_id) = &request.scope
        && project_id.trim().is_empty()
    {
        return Err(RunnerError::InvalidInput("project_id must be non-empty"));
    }
    if matches!(
        request.trigger,
        CheckRunTrigger::Agent | CheckRunTrigger::Owner
    ) && request.observer_operation_id.is_none()
    {
        return Err(RunnerError::InvalidInput(
            "on-demand checks require a caller-scoped observer_operation_id",
        ));
    }
    Ok(())
}
