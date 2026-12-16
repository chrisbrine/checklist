mod batch;
mod execution;
mod submission;
use execution::Execution;

use super::{
    AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    VerifiedOwner,
};
use crate::{
    Error, Store,
    admission::{
        CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Terminal,
        TransactionWork,
    },
    authority,
    base::Lane,
    communication,
    projects::{self, Actor, Fault, ReadError},
    review::{self, batches},
    triages,
};
use checklist_domain::identity::{Audience, Permission};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::{Arc, Mutex};

pub(super) use checklist_store_identity_service::assembly::workflow::Preparation;
pub use checklist_store_identity_service::assembly::workflow::workflow_method;
use checklist_store_identity_service::assembly::workflow::{
    OWNER_AUTHORITY, OWNER_REVIEW, Prepared, TRIAGE, claim_projection_error,
    receipt_projection_error,
};

fn agent_subject(subject: &Subject) -> authority::Subject<'_> {
    authority::Subject::Agent {
        session: subject.issuer_id(),
        principal: subject.principal(),
        generation: subject.generation(),
    }
}

struct ClaimProjection<'a> {
    identity: &'a IdentityService,
    access: &'a str,
    project: &'a str,
    method: &'static str,
    audience: Audience,
    subject: &'a Subject,
    role: &'static str,
    grant: i64,
    transient: &'a Mutex<Option<Value>>,
}

async fn project_workflow_claim(
    input: ClaimProjection<'_>,
    value: &mut Value,
) -> Result<(), AuthError> {
    let ClaimProjection {
        identity,
        access: _,
        project,
        method,
        audience,
        subject: _,
        role: _,
        grant: _,
        transient,
    } = input;
    let fresh = transient.lock().map_err(|_| Error::Conflict)?.take();
    if let Some(fresh) = fresh {
        *value = fresh;
    } else if audience == Audience::Agent
        && matches!(
            method,
            "work_claim"
                | "work_takeover"
                | "work_child_accept"
                | "work_handoff_accept"
                | "batch_claim"
        )
    {
        let (mut tx, _) = identity.store.begin(Lane::Write).await?;
        let current = authorize_claim_projection(&mut tx, &input).await?;
        refresh_claim_tokens(&mut tx, project, method, value, &current).await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn authorize_claim_projection(
    db: &mut PgConnection,
    input: &ClaimProjection<'_>,
) -> Result<Subject, AuthError> {
    let ClaimProjection {
        identity,
        access,
        project,
        method,
        audience,
        subject,
        role,
        grant,
        ..
    } = *input;
    projects::lock_project_work(db, project).await?;
    let current = identity
        .check_access(db, access, audience, subject.authority_epoch())
        .await?;
    if current.issuer_id() != subject.issuer_id() || current.generation() != subject.generation() {
        return Err(Error::Unauthorized.into());
    }
    let action = AgentAction {
        method,
        capability: method,
        role,
        permission: Permission::Write,
    };
    super::owner::check_verified_agent_project(
        db,
        &current,
        crate::admission::Scope::Project {
            id: project,
            grant_generation: grant,
        },
        action,
    )
    .await?;
    Ok(current)
}

async fn refresh_claim_tokens(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    value: &mut Value,
    current: &Subject,
) -> Result<(), AuthError> {
    let actor = agent_subject(current);
    if method == "batch_claim" {
        *value = batches::replay_claims(db, project, value, &actor)
            .await
            .map_err(claim_projection_error)?;
    } else if let Some(id) = value["id"].as_str()
        && let Some(token) = authority::rotate_replayed_claim(db, project, id, &actor)
            .await
            .map_err(claim_projection_error)?
    {
        value["claim_token"] = json!(token);
    }
    Ok(())
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    #[test]
    fn projection_errors_retain_the_committed_command_id() {
        for error in [Error::Conflict, Error::Unauthorized, Error::Database(None)] {
            let code = error.code();
            let projected = receipt_projection_error("committed-command", error.into());
            assert!(
                matches!(projected,
                    AuthError::Store(Error::ReceiptUnavailable { command_id, cause })
                        if command_id == "committed-command" && cause.code() == code
                ),
                "expected RECEIPT_UNAVAILABLE for {code}"
            );
        }
    }

    #[test]
    fn projection_preserves_an_authorized_expired_result() {
        assert!(matches!(
            receipt_projection_error("committed-command", Error::ResultExpired.into()),
            AuthError::Store(Error::ResultExpired)
        ));
    }
}
