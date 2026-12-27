//! Sanitized wire serializers, query parsing, receipt encoding, and DTOs (§7.2–§7.3).

use axum::http::StatusCode;
use checklist_integration_core::{ExternalScope, ExternalVisibility, IntegrationReasonCode};
use checklist_store_admission::{
    Interruption, Operation, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal,
};
use checklist_store_integrations::{
    CheckRunCounts, CheckRunLinkResult, CheckRunRecord, ConnectionRecord, ConnectionState,
    IntegrationLinkRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::error::{ApiError, bad, status_for_wire_code};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopeSuggestion {
    pub canonical_id: String,
    pub display_name: String,
    pub visibility: ExternalVisibility,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ScopeListItem {
    #[serde(flatten)]
    pub scope: ExternalScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_name: Option<String>,
}

pub(crate) fn connection_json(r: ConnectionRecord, show_vault: bool, pending: i64) -> Value {
    let has_cred = r.has_ciphertext || r.vault_secret_name.is_some();
    let install_url = (r.provider_id == checklist_integration_github::GITHUB_PROVIDER_ID
        && r.state == ConnectionState::NeedsAttention
        && r.reason_code == Some(IntegrationReasonCode::InstallationMissing))
    .then(|| checklist_integration_github::app_install_url(&r.account_display));
    let mut m = obj(json!({
        "id": r.id, "provider_id": r.provider_id, "host": r.host, "account_display": r.account_display,
        "setup_method": r.setup_method, "credential_kind": r.credential_kind, "has_credential": has_cred,
        "granted_scopes": r.granted_scopes, "missing_permissions": r.missing_permissions,
        "permission_summary": r.permission_summary, "state": r.state, "pending_action_count": pending,
        "revision": r.revision, "created_at": fmt_ts(r.created_at), "updated_at": fmt_ts(r.updated_at),
    }));
    opt(
        &mut m,
        "vault_secret_name",
        show_vault.then_some(r.vault_secret_name).flatten(),
    );
    opt(&mut m, "reason_code", r.reason_code);
    opt(&mut m, "install_url", install_url);
    opt_ts(&mut m, "expires_at", r.expires_at);
    opt_ts(&mut m, "last_checked_at", r.last_checked_at);
    opt_ts(&mut m, "revoked_at", r.revoked_at);
    Value::Object(m)
}

pub(crate) fn link_json(r: IntegrationLinkRecord) -> Value {
    let mut m = obj(json!({
        "id": r.id, "connection_id": r.connection_id, "provider_id": r.provider_id, "host": r.host,
        "external_scope": r.external_scope, "scope_display": r.scope_display, "visibility": r.visibility,
        "project_id": r.project_id, "epic_mode": r.epic_mode, "filters": r.filters, "start_mode": r.start_mode,
        "start_mode_locked": r.start_mode_locked, "write_back_config": r.write_back_config,
        "activity_notes_enabled": r.activity_notes_enabled, "per_run_cap": r.per_run_cap,
        "has_webhook_secret": r.has_webhook_secret, "state": r.state, "health_state": r.health_state,
        "revision": r.revision, "created_at": fmt_ts(r.created_at), "updated_at": fmt_ts(r.updated_at),
    }));
    opt(&mut m, "epic_id", r.epic_id);
    opt(&mut m, "epic_name_template", r.epic_name_template);
    opt(&mut m, "triage_id", r.triage_id);
    opt_ts(&mut m, "initial_cutoff_at", r.initial_cutoff_at);
    opt(&mut m, "last_error_code", r.last_error_code);
    opt(&mut m, "last_run_summary", r.last_run_summary);
    opt_ts(&mut m, "removed_at", r.removed_at);
    Value::Object(m)
}

pub(crate) fn check_run_json(run: CheckRunRecord, allowed: Option<(&[String], i32)>) -> Value {
    let (res, counts, pid, sc, total, done) = match allowed {
        None => (
            run.per_link_results,
            run.counts,
            run.project_id,
            run.current_scope,
            run.links_total,
            run.links_done,
        ),
        Some((a, vis)) => {
            let (sl, c) = slice_run_results(run.per_link_results, a);
            let done = sl.len() as i32;
            let pid = run.project_id.filter(|p| a.iter().any(|x| x == p));
            let sc = pid.as_ref().and(run.current_scope);
            (sl, c, pid, sc, vis.max(done), done)
        }
    };
    let mut m = obj(json!({
        "id": run.id, "scope_kind": run.scope_kind, "trigger": run.trigger, "state": run.state,
        "links_total": total, "links_done": done, "counts": counts,
        "per_link_results": res, "created_at": fmt_ts(run.created_at),
    }));
    opt(&mut m, "project_id", pid);
    opt(&mut m, "wait_reason", run.wait_reason);
    opt(&mut m, "current_scope", sc);
    opt_ts(&mut m, "started_at", run.started_at);
    opt_ts(&mut m, "finished_at", run.finished_at);
    Value::Object(m)
}

pub(crate) fn slice_run_results(
    results: Vec<CheckRunLinkResult>,
    allowed: &[String],
) -> (Vec<CheckRunLinkResult>, CheckRunCounts) {
    let sl: Vec<_> = results
        .into_iter()
        .filter(|r| allowed.iter().any(|p| p == &r.project_id))
        .collect();
    let counts = sl.iter().fold(CheckRunCounts::default(), |mut a, r| {
        a.new += r.new;
        a.skipped += r.skipped;
        a.carried_over += r.carried_over;
        a.failed += r.failed;
        a
    });
    (sl, counts)
}

pub(crate) fn query_pairs_to_json(
    method: &str,
    pairs: Vec<(String, String)>,
) -> Result<Value, ApiError> {
    let mut obj = Map::new();
    for (k, v) in pairs {
        if method == "integration_scopes_list" && k == "git_remotes" {
            let entry = obj
                .entry(k.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
            let arr = entry
                .as_array_mut()
                .ok_or_else(|| bad(&k, "type conflict"))?;
            arr.push(Value::String(v));
            continue;
        }
        let val = if method == "integration_link_preview" && k == "filters" {
            serde_json::from_str(&v).map_err(|_| bad("filters", "invalid JSON"))?
        } else {
            convert_scalar(method, &k, v)?
        };
        if obj.insert(k.clone(), val).is_some() {
            return Err(bad(&k, "duplicate query param"));
        }
    }
    Ok(Value::Object(obj))
}

fn convert_scalar(method: &str, k: &str, v: String) -> Result<Value, ApiError> {
    match (method, k) {
        ("integration_providers", "include_disabled") => match v.as_str() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(bad(k, "must be boolean")),
        },
        ("integration_scopes_list", "limit") | ("integration_link_preview", "per_run_cap") => v
            .parse::<i64>()
            .map(|n| json!(n))
            .map_err(|_| bad(k, "must be integer")),
        _ => Ok(Value::String(v)),
    }
}

pub fn receipt_to_wire(receipt: &Receipt) -> (StatusCode, Value) {
    let cid = &receipt.command_id;
    match &receipt.outcome {
        ReceiptOutcome::Terminal(t) => terminal_to_wire(cid, t),
        ReceiptOutcome::Operation(op) => match &op.state {
            OperationState::Queued | OperationState::Running => (
                StatusCode::ACCEPTED,
                json!({ "command_id": cid, "command_outcome": "accepted", "operation_id": op.id, "data": { "id": op.id, "revision": op.revision } }),
            ),
            OperationState::Succeeded(b) => success_body_to_wire(cid, b),
            OperationState::Failed(t) => terminal_to_wire(cid, t),
            OperationState::Interrupted(r) => interrupted_wire(cid, op, *r),
        },
        ReceiptOutcome::HistoricalStatus { state } => (
            StatusCode::OK,
            json!({ "command_id": cid, "command_outcome": "historical", "data": { "state": state } }),
        ),
    }
}

fn interrupted_wire(cid: &str, op: &Operation, reason: Interruption) -> (StatusCode, Value) {
    let code = match reason {
        Interruption::Interrupted => "OPERATION_INTERRUPTED",
        Interruption::Restored => "OPERATION_RESTORED",
    };
    (
        StatusCode::CONFLICT,
        json!({ "command_id": cid, "command_outcome": "rejected", "operation_id": op.id, "error": { "code": code, "details": { "recoverable": op.recoverable } } }),
    )
}

fn terminal_to_wire(cid: &str, terminal: &Terminal) -> (StatusCode, Value) {
    match terminal {
        Terminal::Success(b) => success_body_to_wire(cid, b),
        Terminal::Failure { code, body } => {
            let d = match body {
                Some(ReceiptBody::Inline(v)) => v.clone(),
                _ => json!({}),
            };
            (
                status_for_wire_code(code),
                json!({ "command_id": cid, "command_outcome": "rejected", "error": { "code": code, "message": code, "details": d } }),
            )
        }
    }
}

fn success_body_to_wire(cid: &str, body: &ReceiptBody) -> (StatusCode, Value) {
    match body {
        ReceiptBody::Inline(d) => (
            StatusCode::OK,
            json!({ "command_id": cid, "command_outcome": "succeeded", "data": d }),
        ),
        ReceiptBody::Payload(_) => (
            StatusCode::CONFLICT,
            json!({ "command_id": cid, "command_outcome": "rejected", "error": { "code": "RECEIPT_UNAVAILABLE", "details": {} } }),
        ),
    }
}

fn obj(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}
fn opt<T: Serialize>(m: &mut Map<String, Value>, k: &str, v: Option<T>) {
    if let Some(v) = v
        && let Ok(j) = serde_json::to_value(v)
    {
        m.insert(k.to_owned(), j);
    }
}
fn opt_ts(m: &mut Map<String, Value>, k: &str, ts: Option<OffsetDateTime>) {
    if let Some(t) = ts {
        m.insert(k.to_owned(), Value::String(fmt_ts(t)));
    }
}
fn fmt_ts(ts: OffsetDateTime) -> String {
    ts.format(&Rfc3339).unwrap_or_default()
}
