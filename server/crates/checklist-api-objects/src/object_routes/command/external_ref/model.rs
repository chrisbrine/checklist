use super::super::Failure;
use axum::http::StatusCode;
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_object_operations::reads::{Read, Representation};
use checklist_store_admission::{CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork};
use checklist_store_core::Error as StoreError;
use checklist_store_runtime::events::EventDraft;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

pub(super) const MAX_READ_RANGE: u64 = 8 * 1024 * 1024;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceRefInput {
    kind: String, pub(super) relative_path: String, pub(super) size: u64,
    pub(super) sha256: Digest, pub(super) workspace_id: String,
    pub(super) root_fingerprint: Digest, pub(super) observed_at: String,
    #[serde(default)] pub(super) evidence_class: Option<String>,
    #[serde(default)] proof_digest: Option<Digest>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct Add {
    mode: String, pub(in super::super) task_id: String, pub(super) name: String,
    expected_sha256: Digest, pub(super) expected_revision: Option<i64>,
    pub(super) description: Option<String>, pub(super) source: WorkspaceRefInput,
}

#[derive(sqlx::FromRow)]
pub(super) struct ReadRow {
    id: String, task_id: Option<String>, revision: i64, name: String, mode: String,
    pub(super) availability: String, sha256: Option<String>, size: Option<i64>,
    unlinked: bool, pub(super) details: Value,
}

impl Add {
    pub(in super::super) fn parse(value: Value) -> Result<Self, Failure> {
        let req: Self = serde_json::from_value(value).map_err(|_| Failure::invalid())?;
        if req.mode != "external_reference" || req.source.kind != "workspace_reference" { return Err(Failure::invalid()); }
        if !identifier_valid(&req.task_id) { return Err(Failure { details: json!({"field": "task_id"}), ..Failure::invalid() }); }
        if !checklist_domain::clean_external_relative_path(&req.source.relative_path) {
            return Err(Failure::new(StatusCode::BAD_REQUEST, "SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        if req.source.sha256 != req.expected_sha256 { return Err(Failure::new(StatusCode::CONFLICT, "SOURCE_CHANGED")); }
        if req.source.proof_digest.is_some_and(|p| p != proof_digest(&req.source)) || !req.fields_valid() {
            return Err(Failure::invalid());
        }
        Ok(req)
    }

    fn fields_valid(&self) -> bool {
        identifier_valid(&self.source.workspace_id) && i64::try_from(self.source.size).is_ok()
            && valid_name(&self.name) && self.expected_revision.is_none_or(|r| r >= 0)
            && self.description.as_ref().is_none_or(|d| d.len() <= 4000)
            && self.source.evidence_class.as_deref().is_none_or(|c| matches!(c, "image" | "text_record"))
            && (1..=64).contains(&self.source.observed_at.len())
    }
}

pub(super) fn check_ticket_row(
    row: &PgRow, expected_revision: Option<i64>,
) -> Result<Option<TransactionWork<CommandOutcome>>, StoreError> {
    let rev: i64 = row.try_get("revision")?;
    let inactive = [row.try_get::<bool, _>("archived")?, row.try_get("trashed")?, row.try_get("purged")?]
        .into_iter().any(|flag| flag);
    if inactive { return Ok(Some(fail_work("TICKET_ARCHIVED", 409, json!({"field": "task_id"})))); }
    if expected_revision.is_some_and(|exp| exp != rev) { return Ok(Some(fail_work("REVISION_CONFLICT", 412, json!({})))); }
    Ok(None)
}

pub(super) fn build_add_work(
    project: &str, task_id: &str, (att_id, ws_rev, req): (&str, i64, &Add),
    (principal, issuer_id, owner, proof): (&str, &str, bool, Option<Uuid>),
) -> (Value, TransactionWork<CommandOutcome>) {
    let origin = if owner { "owner_workspace" } else { "agent_workspace" };
    let wref = json!({
        "workspace_id": req.source.workspace_id, "workspace_revision": ws_rev,
        "root_fingerprint": req.source.root_fingerprint, "relative_path": req.source.relative_path,
        "observed_at": req.source.observed_at, "verified_host_scope": true,
    });
    let details = json!({
        "author": principal, "author_session_id": (!owner).then_some(issuer_id), "origin": origin,
        "description": req.description, "evidence_class": req.source.evidence_class, "workspace_reference": wref,
    });
    let data = json!({
        "id": att_id, "project_id": project, "task_id": task_id, "revision": 1, "name": req.name,
        "mode": "external_reference", "availability": "available", "size": req.source.size,
        "sha256": req.source.sha256, "description": req.description, "author": principal,
        "origin": origin, "keep_original": false, "unlinked": false, "workspace_reference": wref,
    });
    let mut work = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(data))));
    work.events.push(EventDraft {
        id: Uuid::new_v4(), project_id: Some(project.into()), entity_id: Some(att_id.into()),
        actor: principal.into(), kind: "attachment_added".into(), entity_kind: Some("attachment".into()),
        entity_revision: Some(1), visibility: "project".into(), visibility_key: None, owner_proof_id: proof,
        payload: json!({"attachment_id": att_id, "task_id": task_id, "mode": "external_reference", "revision": 1}),
    });
    (details, work)
}

pub(super) fn check_read_row(row: &ReadRow, expected_revision: Option<i64>) -> Option<TransactionWork<CommandOutcome>> {
    if row.mode != "external_reference" || row.unlinked { return Some(fail_work("NOT_FOUND", 404, json!({}))); }
    if expected_revision.is_some_and(|exp| exp != row.revision) { return Some(fail_work("REVISION_CONFLICT", 412, json!({}))); }
    None
}

pub(super) fn build_read_work(project: &str, req: &Read, row: ReadRow, wref: Value) -> TransactionWork<CommandOutcome> {
    let size = row.size.unwrap_or(0).max(0) as u64;
    let Some((offset, length)) = select_range(size, req.offset, req.length) else {
        return fail_work("INVALID_INPUT", 400, json!({"reason": "range_invalid"}));
    };
    let rep = if req.representation == Representation::Metadata { "metadata" } else { "original" };
    let data = json!({
        "id": row.id, "project_id": project, "task_id": row.task_id, "revision": row.revision,
        "name": row.name, "mode": "external_reference", "availability": row.availability,
        "size": size, "sha256": row.sha256, "description": row.details.get("description"),
        "author": row.details.get("author"), "origin": row.details.get("origin"),
        "keep_original": false, "unlinked": false, "representation": rep,
        "offset": offset, "length": length, "next_offset": offset + length, "eof": offset + length == size,
        "workspace_reference": wref,
    });
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(data))))
}

pub(super) fn select_range(size: u64, offset: Option<u64>, length: Option<u64>) -> Option<(u64, u64)> {
    let offset = offset.unwrap_or(0);
    if offset > size { return None; }
    let length = length.unwrap_or((size - offset).min(MAX_READ_RANGE));
    (length <= MAX_READ_RANGE && offset.checked_add(length).is_some_and(|e| e <= size)).then_some((offset, length))
}

pub(super) fn fail_work(code: &str, status: u16, details: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: code.into(), body: Some(ReceiptBody::Inline(json!({"status": status, "details": details}))),
    }))
}

pub(super) fn receipt_reply(receipt: Receipt) -> Result<Value, Failure> {
    let ReceiptOutcome::Terminal(terminal) = receipt.outcome else { return Err(StoreError::Conflict.into()); };
    match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => Ok(json!({"data": data, "command_id": receipt.command_id, "command_outcome": "succeeded"})),
        Terminal::Failure { code, body } => {
            let mut fault = Failure::new(StatusCode::CONFLICT, code);
            if let Some(ReceiptBody::Inline(body)) = body {
                fault.status = body["status"].as_u64().and_then(|s| StatusCode::from_u16(s as u16).ok()).unwrap_or(fault.status);
                fault.details = body["details"].clone();
            }
            Err(fault.with_command(receipt.command_id, "rejected"))
        }
        _ => Err(StoreError::Conflict.into()),
    }
}

fn proof_digest(src: &WorkspaceRefInput) -> Digest {
    Digest::hash(format!("checklist-extref-v1\0{}\0{}\0{}\0{}\0{}", src.workspace_id, src.root_fingerprint, src.relative_path, src.size, src.sha256).as_bytes())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && !name.contains(['/', '\\', '%']) && !name.chars().any(char::is_control)
}
