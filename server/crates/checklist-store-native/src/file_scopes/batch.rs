use super::*;
use checklist_domain::{authority::Scopes, identity::identifier_valid};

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

pub async fn batch_claim_requests(
    db: &mut PgConnection,
    project: &str,
    batch: &str,
) -> Result<Vec<RequestedFile>, Error> {
    let scopes = frozen_scopes(db, project, batch)
        .await?
        .ok_or(Error::Conflict)?;
    let req = |f: FileScope| RequestedFile {
        path: f.declared_path,
        access: f.access,
    };
    Ok(scopes.into_iter().flatten().map(req).collect())
}

pub async fn transfer_claim_requests(
    db: &mut PgConnection,
    subject: FileScopeSubject<'_>,
    target: (&str, &str, bool),
    workspace: (&str, i64),
) -> Result<Vec<RequestedFile>, Error> {
    Ok(offered_transfer_files(db, subject, target, Some(workspace))
        .await?
        .unwrap_or_default())
}

// Diagnostic only. Never derive a binding or authorize files from this query.
pub(super) async fn classify_missing_binding(
    db: &mut PgConnection,
    subject: FileScopeSubject<'_>,
    project: &str,
) -> Result<Verification, Error> {
    let mismatch: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.sessions s
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.machine_id=s.machine_id
         WHERE s.id=$1 AND s.authorization_generation=$2 AND w.project_id<>$3
           AND w.revoked_at IS NULL AND w.revision=b.workspace_revision)",
    )
    .bind(subject.id)
    .bind(subject.generation)
    .bind(project)
    .fetch_one(db)
    .await?;
    Ok(refused(if mismatch {
        "workspace_project_mismatch"
    } else {
        INVALID
    }))
}

pub(super) async fn transfer_access(
    db: &mut PgConnection,
    subject: FileScopeSubject<'_>,
    method: &str,
    project: &str,
    args: &Value,
) -> Result<Option<Vec<Access>>, Error> {
    let child = method == "work_child_accept";
    let key = if child { "delegation_id" } else { "offer_id" };
    let Some(id) = args[key]
        .as_str()
        .filter(|v| identifier_valid(v) && args.get("file_scopes").is_none())
    else {
        return Ok(None);
    };
    let files = offered_transfer_files(db, subject, (project, id, child), None).await?;
    Ok(files.map(|fs| fs.into_iter().map(|f| f.access).collect()))
}

fn same_ws(src: (Option<&str>, Option<i64>), skip: Option<(&str, i64)>) -> bool {
    skip.is_some_and(|(ws, rev)| src == (Some(ws), Some(rev)))
}

async fn offered_transfer_files(
    db: &mut PgConnection,
    subject: FileScopeSubject<'_>,
    (project, id, child): (&str, &str, bool),
    skip: Option<(&str, i64)>,
) -> Result<Option<Vec<RequestedFile>>, Error> {
    if child {
        return offered_delegation_files(db, subject, project, id, skip).await;
    }
    let rows: Vec<(Option<String>, Option<i64>, String, String)> = sqlx::query_as(
        "SELECT a.details->>'workspace_id', (a.details->>'workspace_revision')::bigint,
                r.canonical_path, r.permission
         FROM checklist.handoffs h
         JOIN checklist.attempts a ON a.project_id=h.project_id AND a.id=h.from_attempt_id
         JOIN checklist.reservations r ON r.project_id=h.project_id AND r.attempt_id=h.from_attempt_id
         WHERE h.project_id=$1 AND h.id=$2 AND h.state='offered'
           AND h.target_session_id=$3 AND h.target_generation=$4
           AND r.scope_kind='file' AND r.released_at IS NULL
         ORDER BY r.ordinal",
    )
    .bind(project)
    .bind(id)
    .bind(subject.id)
    .bind(subject.generation)
    .fetch_all(&mut *db)
    .await?;
    if rows
        .first()
        .is_some_and(|(w, r, _, _)| same_ws((w.as_deref(), *r), skip))
    {
        return Ok(Some(Vec::new()));
    }
    Ok(rows
        .into_iter()
        .map(|(_, _, path, p)| parse_access(&p).map(|access| RequestedFile { path, access }))
        .collect())
}

type DelegationRow = (Option<String>, Option<i64>, Value, Option<Uuid>);

async fn offered_delegation_files(
    db: &mut PgConnection,
    subject: FileScopeSubject<'_>,
    project: &str,
    id: &str,
    skip: Option<(&str, i64)>,
) -> Result<Option<Vec<RequestedFile>>, Error> {
    let row: Option<DelegationRow> = sqlx::query_as(
        "SELECT a.details->>'workspace_id', (a.details->>'workspace_revision')::bigint,
                w.details::jsonb, w.payload_id
         FROM checklist.workflow_records w
         JOIN checklist.attempts a ON a.project_id=w.project_id AND a.id=w.parent_id
         WHERE w.project_id=$1 AND w.id=$2 AND w.family='delegation' AND w.state='offered'
           AND w.details->>'target_session_id'=$3 AND (w.details->>'target_generation')::bigint=$4",
    )
    .bind(project)
    .bind(id)
    .bind(subject.id)
    .bind(subject.generation)
    .fetch_optional(&mut *db)
    .await?;
    let Some((src_ws, src_rev, details, payload)) = row else {
        return Ok(None);
    };
    if same_ws((src_ws.as_deref(), src_rev), skip) {
        return Ok(Some(Vec::new()));
    }
    let stored = match payload {
        Some(p) => checklist_store_admission::read_receipt_payload(db, p).await?,
        None => details["scopes"].clone(),
    };
    Ok(parse_delegated_files(stored))
}

pub(super) fn parse_access(p: &str) -> Option<Access> {
    match p {
        "read" => Some(Access::Read),
        "write" => Some(Access::Write),
        _ => None,
    }
}

pub(super) fn parse_delegated_files(stored: Value) -> Option<Vec<RequestedFile>> {
    serde_json::from_value::<Scopes>(stored).ok().map(|s| {
        s.files
            .into_iter()
            .map(|f| RequestedFile {
                path: f.canonical_path,
                access: f.access,
            })
            .collect()
    })
}
