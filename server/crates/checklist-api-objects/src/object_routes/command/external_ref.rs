mod model;

pub(super) use model::Add;
use super::{Caller, Failure};
use checklist_domain::identity::{Digest, Permission, identifier_valid};
use checklist_object_operations::reads::{Read, Representation};
use checklist_store_admission::{CommandOutcome, RemovalScope, TransactionWork};
use checklist_store_core::{Error as StoreError, postgres::Pool};
use checklist_store_runtime::identity::{AgentAction, AgentCommand, IdentityService, Mutation};
#[cfg(test)]
use model::{MAX_READ_RANGE, select_range};
use model::{ReadRow, build_add_work, build_read_work, check_read_row, check_ticket_row, fail_work, receipt_reply};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

#[derive(Clone)]
pub(super) enum Target {
    Add(Uuid, Box<Add>),
    Read(Read),
    UnmanagedUpdate,
}

async fn is_external_reference(pool: &Pool, project: &str, id: &str) -> Result<bool, Failure> {
    if !identifier_valid(project) || id.is_empty() || id.len() > 300 { return Ok(false); }
    let found: Option<bool> = sqlx::query_scalar(
        "SELECT mode = 'external_reference' FROM checklist.attachments WHERE project_id = $1 AND id = $2",
    ).bind(project).bind(id).fetch_optional(pool).await.map_err(StoreError::from)?;
    Ok(found.unwrap_or(false))
}

pub(super) async fn authorized_external(
    (identity, pool, caller): (&IdentityService, &Pool, &Caller<'_>),
    project: &str, (method, permission, id): (&'static str, Permission, &str),
) -> Result<bool, Failure> {
    if !identifier_valid(project) { return Err(Failure::invalid()); }
    let base = AgentAction { method, capability: method, role: "worker", permission };
    caller.action(identity, project, base).await?;
    is_external_reference(pool, project, id).await
}

pub(super) async fn execute(
    identity: &IdentityService, caller: &Caller<'_>, project: &str,
    target: Target, args: &Value, mutation: Mutation<'_>,
) -> Result<Value, Failure> {
    if !identifier_valid(project) { return Err(Failure::invalid()); }
    let (method, write) = match target {
        Target::Add(..) => ("attachment_add", true),
        Target::Read(_) => ("attachment_read", false),
        Target::UnmanagedUpdate => ("attachment_update", true),
    };
    let base = AgentAction { method, capability: method, role: "worker", permission: if write { Permission::Write } else { Permission::Read } };
    let action = caller.action(identity, project, base).await?;
    let issuer = caller.issuer(method, write);
    let (owner, issuer_id, principal, proj) = (issuer.owner, issuer.id.to_owned(), caller.subject.principal().to_owned(), project.to_owned());
    if !owner {
        return submit_agent_ref(identity, caller.access, (project, action, args, mutation), target, (proj, principal, issuer_id)).await;
    }
    let mut cmd = mutation.owner_command(method, args);
    cmd.project = Some(project);
    cmd.removal_scope = RemovalScope::Project;
    let receipt = identity.submit_owner(caller.access, cmd, move |db, proof| {
        let (t, p, i, pr) = (target.clone(), proj.clone(), issuer_id.clone(), principal.clone());
        Box::pin(async move { apply_target(db, &p, &t, (&pr, &i, true, Some(proof.proof_id()))).await })
    }).await.map_err(Failure::from)?;
    receipt_reply(receipt)
}

async fn submit_agent_ref(
    identity: &IdentityService, access: &str,
    (project, action, args, mutation): (&str, AgentAction, &Value, Mutation<'_>),
    target: Target, (proj, principal, issuer_id): (String, String, String),
) -> Result<Value, Failure> {
    if mutation.signature.is_some() { return Err(Failure::invalid()); }
    let cmd = AgentCommand { project, action, args, mutation: Mutation { command_id: mutation.command_id, admission: mutation.admission, signature: None } };
    let receipt = identity.submit_agent(access, cmd, async move |db| {
        apply_target(db, &proj, &target, (&principal, &issuer_id, false, None)).await
    }).await.map_err(Failure::from)?;
    receipt_reply(receipt)
}

async fn apply_target(
    db: &mut PgConnection, project: &str, target: &Target, actor: (&str, &str, bool, Option<Uuid>),
) -> Result<TransactionWork<CommandOutcome>, StoreError> {
    match target {
        Target::Add(command, req) => apply_add(db, project, (*command, req), actor).await,
        Target::Read(req) => apply_read(db, project, req, actor.1, actor.2).await,
        Target::UnmanagedUpdate => Ok(fail_work(
            "INVALID_INPUT", 400,
            json!({"reason": "external_reference_unmanaged", "message": "External reference originals are never managed, held, or removed by Checklist cleanup."}),
        )),
    }
}

async fn resolve_add_target(
    db: &mut PgConnection, project: &str, req: &Add, caller: (&str, bool),
) -> Result<Result<(String, i64), TransactionWork<CommandOutcome>>, StoreError> {
    let task_id = match crate::ticket_key::resolve_ticket_id(db, project, &req.task_id).await? {
        Ok(id) => id,
        Err((code, status)) => return Ok(Err(fail_work(code, status, json!({"field": "task_id"})))),
    };
    let Some(ws_rev) = verify_workspace_scope(db, project, caller, (&req.source.workspace_id, req.source.root_fingerprint.as_bytes())).await? else {
        return Ok(Err(fail_work("FILE_ACCESS_REQUIRED", 403, json!({"reason": "verified_workspace_scope_required"}))));
    };
    Ok(Ok((task_id, ws_rev)))
}

async fn apply_add(
    db: &mut PgConnection, project: &str, (command, req): (Uuid, &Add),
    actor: (&str, &str, bool, Option<Uuid>),
) -> Result<TransactionWork<CommandOutcome>, StoreError> {
    let (task_id, ws_rev) = match resolve_add_target(db, project, req, (actor.1, actor.2)).await? {
        Ok(found) => found,
        Err(fail) => return Ok(fail),
    };
    let Some(row) = sqlx::query(
        "SELECT revision, archived, trashed, purged FROM checklist.tickets WHERE project_id = $1 AND id = $2 FOR UPDATE",
    ).bind(project).bind(&task_id).fetch_optional(&mut *db).await? else { return Ok(fail_work("NOT_FOUND", 404, json!({"field": "task_id"}))); };
    if let Some(fail) = check_ticket_row(&row, req.expected_revision)? { return Ok(fail); }
    let att_id = command.to_string();
    let (details, work) = build_add_work(project, &task_id, (&att_id, ws_rev, req), actor);
    sqlx::query(
        "INSERT INTO checklist.attachments \
         (project_id, id, task_id, revision, name, mode, availability, sha256, size, keep_original, unlinked, details, created_at) \
         VALUES ($1, $2, $3, 1, $4, 'external_reference', 'available', $5, $6, false, false, $7, clock_timestamp())",
    ).bind(project).bind(&att_id).bind(&task_id).bind(&req.name)
        .bind(req.source.sha256.as_bytes()).bind(req.source.size as i64).bind(&details)
        .execute(&mut *db).await?;
    Ok(work)
}

async fn apply_read(
    db: &mut PgConnection, project: &str, req: &Read, issuer_id: &str, owner: bool,
) -> Result<TransactionWork<CommandOutcome>, StoreError> {
    if req.representation == Representation::Preview || req.object_version.is_some() {
        return Ok(fail_work("INVALID_INPUT", 400, json!({"reason": "external_reference_original_only"})));
    }
    let Some(raw) = sqlx::query(
        "SELECT id, task_id, revision, name, mode, availability, encode(sha256, 'hex') AS sha256, size, unlinked, details \
         FROM checklist.attachments WHERE project_id = $1 AND id = $2",
    ).bind(project).bind(&req.attachment_id).fetch_optional(&mut *db).await? else { return Ok(fail_work("NOT_FOUND", 404, json!({}))); };
    let row = ReadRow::from_row(&raw)?;
    if let Some(fail) = check_read_row(&row, req.expected_revision) { return Ok(fail); }
    let wref = row.details.get("workspace_reference").cloned().unwrap_or(Value::Null);
    if let Some(failure) = check_original_read(db, project, req.representation, (issuer_id, owner), (&row.availability, &wref)).await? { return Ok(failure); }
    Ok(build_read_work(project, req, row, wref))
}

async fn check_original_read(
    db: &mut PgConnection, project: &str, rep: Representation, caller: (&str, bool), (availability, wref): (&str, &Value),
) -> Result<Option<TransactionWork<CommandOutcome>>, StoreError> {
    if rep != Representation::Original { return Ok(None); }
    if availability == "changed" { return Ok(Some(fail_work("EXTERNAL_REFERENCE_CHANGED", 409, json!({"availability": availability})))); }
    if availability != "available" { return Ok(Some(fail_work("EXTERNAL_REFERENCE_UNAVAILABLE", 410, json!({"availability": availability})))); }
    let ws_id = wref["workspace_id"].as_str().unwrap_or("");
    let fp: Option<Digest> = serde_json::from_value(wref["root_fingerprint"].clone()).ok();
    let scoped = match fp { Some(fp) => verify_workspace_scope(db, project, caller, (ws_id, fp.as_bytes())).await?, None => None };
    Ok(scoped.is_none().then(|| fail_work("FILE_ACCESS_REQUIRED", 403, json!({"reason": "workspace_scope_required"}))))
}

async fn verify_workspace_scope(
    db: &mut PgConnection, project: &str, (issuer_id, owner): (&str, bool), (workspace_id, root_fp): (&str, &[u8]),
) -> Result<Option<i64>, StoreError> {
    if workspace_id.is_empty() { return Ok(None); }
    if owner {
        return sqlx::query_scalar(
            "SELECT revision FROM checklist.workspace_grants WHERE id = $1 AND project_id = $2 AND root_fingerprint = $3 AND revoked_at IS NULL",
        ).bind(workspace_id).bind(project).bind(root_fp).fetch_optional(&mut *db).await.map_err(Into::into);
    }
    sqlx::query_scalar(
        "SELECT w.revision FROM checklist.identity_broker_sessions b \
         JOIN checklist.project_grants g ON g.project_id = $1 AND g.issuer_id = b.session_id AND g.revoked_at IS NULL \
         JOIN checklist.workspace_grants w ON w.id = COALESCE(g.workspace_id, b.workspace_id) \
         WHERE b.session_id = $2 AND w.id = $3 AND w.project_id = $1 AND w.root_fingerprint = $4 AND w.revoked_at IS NULL \
           AND (w.id <> b.workspace_id OR w.revision = b.workspace_revision)",
    ).bind(project).bind(issuer_id).bind(workspace_id).bind(root_fp).fetch_optional(&mut *db).await.map_err(Into::into)
}

#[cfg(test)]
#[path = "external_ref_tests.rs"]
mod tests;
