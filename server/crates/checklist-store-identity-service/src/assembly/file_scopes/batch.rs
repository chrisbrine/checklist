use super::*;
use crate::assembly::{AgentAction, authorization, workflow::Preparation};
use checklist_domain::{
    authority::BatchClaimScope,
    identity::{Permission, identifier_valid},
};
use checklist_store_admission::Scope;

pub(super) async fn frozen_scopes(
    db: &mut PgConnection,
    project: &str,
    batch: &str,
) -> Result<Option<Vec<Vec<FileScope>>>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT snapshot->'file_scopes' FROM checklist.batch_members
         WHERE project_id=$1 AND batch_id=$2 ORDER BY ordinal",
    )
    .bind(project)
    .bind(batch)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| serde_json::from_value(row).ok())
        .collect())
}

/// Read only the coordinates needed to attest an exact authorized claim.
pub async fn claim_requests(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    batch: &BatchClaimScope,
) -> Result<Vec<RequestedFile>, Error> {
    let project = &batch.project_id;
    if !identifier_valid(project) || !identifier_valid(&batch.batch_id) {
        return Err(Error::InvalidInput);
    }
    let grant_generation = authorization::project_generation(db, subject, project).await?;
    let preparation =
        Preparation::for_method("batch_claim", project, &json!({"batch_id":batch.batch_id}));
    let action = AgentAction {
        method: "batch_claim",
        capability: "batch_claim",
        role: preparation.role(db).await?,
        permission: Permission::Write,
    };
    let scope = Scope::Project {
        id: project,
        grant_generation,
    };
    authorization::check_agent_project(db, subject, scope, action).await?;
    let scopes = frozen_scopes(db, project, &batch.batch_id)
        .await?
        .ok_or(Error::Conflict)?;
    Ok(scopes
        .into_iter()
        .flatten()
        .map(|file| RequestedFile {
            path: file.declared_path,
            access: file.access,
        })
        .collect())
}

// Diagnostic only. Never derive a binding or authorize files from this query.
pub(super) async fn classify_missing_binding(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<Verification, Error> {
    let mismatch: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.sessions s
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.machine_id=s.machine_id
         WHERE s.id=$1 AND s.authorization_generation=$2 AND w.project_id<>$3
           AND w.revoked_at IS NULL AND w.revision=b.workspace_revision)",
    )
    .bind(&subject.id)
    .bind(subject.generation)
    .bind(project)
    .fetch_one(db)
    .await?;
    Ok(if mismatch {
        Verification::refused("workspace_project_mismatch")
    } else {
        Verification::invalid()
    })
}
