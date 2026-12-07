//! Dispatch adapters for the existing command and machine observation edges.

use checklist_store_admission::Receipt;
use checklist_store_core::{AuthError, Error};
use checklist_store_native::{desktop::Target, handoff::observation::Observation};
use checklist_store_runtime::identity::{IdentityService, Mutation};
use serde::Deserialize;
use serde_json::Value;

pub use checklist_store_runtime::native_handoff::{PREPARE, WORKER_COMMANDS, agent_action};
pub const DELIVERY_STATUS_FIELDS: &[&str] = &[
    "task_id",
    "session_id",
    "installation",
    "authorization_generation",
    "expected_revision",
];

pub fn submit<'a>(
    service: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    method: &'a str,
    args: &'a Value,
    mutation: Mutation<'a>,
) -> futures_util::future::BoxFuture<'a, Result<Receipt, AuthError>> {
    if method == PREPARE {
        Box::pin(service.native_handoff_prepare(access, project, args, mutation))
    } else {
        Box::pin(service.native_handoff_worker(access, project, method, args, mutation))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    target: Target,
    observation: Observation,
}

pub fn is_observation(body: &Value) -> bool {
    matches!(
        body["observation"]["kind"].as_str(),
        Some("codex_handoff_start" | "codex_handoff_owner_send")
    )
}

/// Called from the bounded, strict JSON /v1/host/observations dispatcher.
pub async fn observe(
    service: &IdentityService,
    bearer: &str,
    body: Value,
) -> Result<Value, AuthError> {
    let request: Request = serde_json::from_value(body).map_err(|_| Error::InvalidInput)?;
    service
        .native_handoff_observe(bearer, &request.target, request.observation)
        .await
}
