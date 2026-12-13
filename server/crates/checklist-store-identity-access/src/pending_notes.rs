//! CL-410: observe pending notes on eligible replies to a native pickup session.
//! A separate snapshot gives a replayed receipt a fresh read. A reconnect can
//! continue delivery carry.
use crate::{IdentityService, Subject, owner::credential_identity};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_communication_service::communication::{
    PICKUP_ROLES, PendingSelection, attach_pending_notes, current_designation, pending_notes,
    pending_notes_unavailable,
};
use checklist_store_identity_service::assembly::{
    AgentAction, audience, live_actions::live_agent_actions_all,
};
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;

impl IdentityService {
    /// Returns `result` unchanged for an error, an owner or assistant caller,
    /// or a caller with no pending note. A lookup error adds `status=unavailable`.
    /// A status reply passes `wait` false: during a maintenance hold it reports
    /// pending notes as unavailable at once instead of waiting on the fence.
    pub async fn with_pending_notes(
        &self,
        access: &str,
        args: &Value,
        mut result: Value,
        wait: bool,
    ) -> Value {
        if result["isError"] != false
            || !result["structuredContent"].is_object()
            || !matches!(audience(access), Ok(Audience::Agent))
        {
            return result;
        }
        match self
            .observe_pending_notes(access, args["project_id"].as_str(), wait)
            .await
        {
            Ok(Some(notes)) => attach_pending_notes(&mut result, notes),
            Ok(None) => (),
            Err(_) => attach_pending_notes(&mut result, pending_notes_unavailable()),
        }
        result
    }

    async fn observe_pending_notes(
        &self,
        access: &str,
        project: Option<&str>,
        wait: bool,
    ) -> Result<Option<Value>, ReadError> {
        let mut snapshot = self
            .inbox_snapshot(access, Audience::Agent, project, wait)
            .await?;
        if snapshot.carry_deferred {
            return Ok(Some(pending_notes_unavailable()));
        }
        observe(&mut snapshot.tx, &snapshot.caller, project).await
    }
}

async fn observe(
    db: &mut PgConnection,
    subject: &Subject,
    project: Option<&str>,
) -> Result<Option<Value>, ReadError> {
    let pickup = PICKUP_ROLES.map(|role| AgentAction {
        method: "session_inbox",
        capability: "session_inbox",
        role,
        permission: Permission::Read,
    });
    let eligible: Vec<String> = live_agent_actions_all(db, subject.issuer_id())
        .await?
        .into_iter()
        .filter(|live| pickup.iter().any(|action| live.permits(*action)))
        .map(|live| live.project)
        .collect();
    if eligible.is_empty() {
        return Ok(None);
    }
    let caller = credential_identity(subject);
    let designated = current_designation(db, &caller)
        .await?
        .is_some_and(|current| eligible.contains(&current.home_project));
    let selection = PendingSelection {
        explicit_project: project,
        eligible_projects: &eligible,
        designated,
    };
    pending_notes(db, &caller, selection).await
}
