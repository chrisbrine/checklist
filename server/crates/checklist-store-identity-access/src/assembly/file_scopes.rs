//! Authorize and delegate host-signed file scope evidence verification to `checklist-store-native`.
use super::{AgentAction, CredentialIdentity, authorization};
use checklist_domain::{
    authority::{FileScopeLookup, RequestedFile, TransferClaimScope},
    identity::{Origin, Permission, identifier_valid},
};
use checklist_store_admission::Scope;
use checklist_store_core::Error;
use checklist_store_native::file_scopes::{
    FileScopeSubject, batch_claim_requests, transfer_claim_requests,
};
pub use checklist_store_native::file_scopes::{Verification, validate_fresh_file_scopes};
use serde_json::Value;
use sqlx::PgConnection;

fn scope_subject(subject: &CredentialIdentity) -> FileScopeSubject<'_> {
    FileScopeSubject {
        id: &subject.id,
        generation: subject.generation,
        audience: subject.audience,
    }
}

pub async fn verify_if_present(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    request: (&str, &'static str, &Value),
    admission: (&str, Option<&str>),
    files: Option<(&Origin, &Value)>,
) -> Result<Verification, Error> {
    checklist_store_native::file_scopes::verify_if_present(
        db,
        scope_subject(subject),
        request,
        admission,
        files,
    )
    .await
}

async fn claim_request_role(
    db: &mut PgConnection,
    project: &str,
    batch_id: &str,
    is_batch: bool,
) -> Result<&'static str, Error> {
    if !is_batch {
        return Ok("worker");
    }
    let phase: Option<String> =
        sqlx::query_scalar("SELECT phase FROM checklist.batches WHERE project_id=$1 AND id=$2")
            .bind(project)
            .bind(batch_id)
            .fetch_optional(db)
            .await?;
    Ok(if phase.as_deref() == Some("review") {
        "reviewer"
    } else {
        "worker"
    })
}

/// Read only the coordinates needed to attest an exact authorized claim or transfer accept.
pub async fn claim_requests(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    lookup: &FileScopeLookup,
    workspace: (&str, i64),
) -> Result<Vec<RequestedFile>, Error> {
    let (p, id, method, child) = match lookup {
        FileScopeLookup::Batch(b) => (&b.project_id, &b.batch_id, "batch_claim", None),
        FileScopeLookup::Transfer(TransferClaimScope::Handoff {
            project_id,
            target_id,
        }) => (project_id, target_id, "work_handoff_accept", Some(false)),
        FileScopeLookup::Transfer(TransferClaimScope::Delegation {
            project_id,
            target_id,
        }) => (project_id, target_id, "work_child_accept", Some(true)),
    };
    if !identifier_valid(p) || !identifier_valid(id) {
        return Err(Error::InvalidInput);
    }
    let grant_generation = authorization::project_generation(db, subject, p).await?;
    let role = claim_request_role(db, p, id, child.is_none()).await?;
    let action = AgentAction {
        method,
        capability: method,
        role,
        permission: Permission::Write,
    };
    let scope = Scope::Project {
        id: p,
        grant_generation,
    };
    authorization::check_agent_project(db, subject, scope, action).await?;
    match child {
        Some(child) => {
            transfer_claim_requests(db, scope_subject(subject), (p, id, child), workspace).await
        }
        None => batch_claim_requests(db, p, id).await,
    }
}
