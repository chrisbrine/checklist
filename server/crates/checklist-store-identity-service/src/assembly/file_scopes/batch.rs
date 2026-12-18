use super::*;
use crate::assembly::{AgentAction, authorization, workflow::Preparation};
use checklist_domain::{
    authority::{BatchClaimScope, Scopes},
    identity::{Permission, identifier_valid},
};
use checklist_store_admission::Scope;

pub(super) async fn frozen_access(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Option<Vec<Vec<Access>>>, Error> {
    let Some(batch) = args["batch_id"].as_str() else {
        return Ok(None);
    };
    let access = |s: Vec<FileScope>| s.into_iter().map(|f| f.access).collect();
    Ok(frozen_scopes(db, project, batch)
        .await?
        .map(|gs| gs.into_iter().map(access).collect()))
}

async fn frozen_scopes(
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
        .map(|r| serde_json::from_value(r).ok())
        .collect())
}

/// Read only the coordinates needed to attest an exact authorized claim.
pub async fn claim_requests(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    batch: &BatchClaimScope,
) -> Result<Vec<RequestedFile>, Error> {
    let (p, b) = (&batch.project_id, &batch.batch_id);
    if !identifier_valid(p) || !identifier_valid(b) {
        return Err(Error::InvalidInput);
    }
    let grant_generation = authorization::project_generation(db, subject, p).await?;
    let prep = Preparation::for_method("batch_claim", p, &json!({"batch_id": b}));
    let action = AgentAction {
        method: "batch_claim",
        capability: "batch_claim",
        role: prep.role(db).await?,
        permission: Permission::Write,
    };
    let scope = Scope::Project {
        id: p,
        grant_generation,
    };
    authorization::check_agent_project(db, subject, scope, action).await?;
    let scopes = frozen_scopes(db, p, b).await?.ok_or(Error::Conflict)?;
    let req = |f: FileScope| RequestedFile {
        path: f.declared_path,
        access: f.access,
    };
    Ok(scopes.into_iter().flatten().map(req).collect())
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
    let reason = if mismatch {
        "workspace_project_mismatch"
    } else {
        INVALID
    };
    Ok(refused(reason))
}

pub(super) async fn transfer_access(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    method: &str,
    project: &str,
    args: &Value,
) -> Result<Option<Vec<Access>>, Error> {
    let child = method == "work_child_accept";
    let id = args[if child { "delegation_id" } else { "offer_id" }]
        .as_str()
        .filter(|v| identifier_valid(v));
    let Some(id) = id.filter(|_| args.get("file_scopes").is_none()) else {
        return Ok(None);
    };
    if child {
        let row: Option<(Value, Option<Uuid>)> = sqlx::query_as(
            "SELECT details::jsonb, payload_id FROM checklist.workflow_records
             WHERE project_id=$1 AND id=$2 AND family='delegation' AND state='offered'
               AND details->>'target_session_id'=$3 AND (details->>'target_generation')::bigint=$4",
        )
        .bind(project)
        .bind(id)
        .bind(subject.id.as_str())
        .bind(subject.generation)
        .fetch_optional(&mut *db)
        .await?;
        let Some((details, payload)) = row else {
            return Ok(None);
        };
        let stored = match payload {
            Some(p) => checklist_store_admission::read_receipt_payload(db, p).await?,
            None => details["scopes"].clone(),
        };
        return Ok(parse_delegated_access(stored));
    }
    let perms: Vec<String> = sqlx::query_scalar(
        "SELECT r.permission FROM checklist.handoffs h
         JOIN checklist.reservations r ON r.project_id=h.project_id AND r.attempt_id=h.from_attempt_id
         WHERE h.project_id=$1 AND h.id=$2 AND h.state='offered'
           AND h.target_session_id=$3 AND h.target_generation=$4
           AND r.scope_kind='file' AND r.released_at IS NULL
         ORDER BY r.ordinal",
    )
    .bind(project)
    .bind(id)
    .bind(subject.id.as_str())
    .bind(subject.generation)
    .fetch_all(&mut *db)
    .await?;
    Ok(perms.iter().map(|p| parse_access(p)).collect())
}

pub(super) fn parse_access(p: &str) -> Option<Access> {
    (p == "read")
        .then_some(Access::Read)
        .or_else(|| (p == "write").then_some(Access::Write))
}

pub(super) fn parse_delegated_access(stored: Value) -> Option<Vec<Access>> {
    serde_json::from_value::<Scopes>(stored)
        .ok()
        .map(|scopes| scopes.files.into_iter().map(|file| file.access).collect())
}
