//! Pure classification and projection for ticket closeout obligations (CL-326).

use super::db::{NoteRow, SessionAct, SessionRow};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const PROCEDURE_REF: &str = "skills/checklist/references/closeout.md";
pub(super) type SessionBuckets = (Vec<Value>, Vec<Value>, usize, BTreeMap<&'static str, usize>);

pub(super) fn build_wait_notices(
    waits: &[Value],
    disp: &BTreeSet<(String, String)>,
    is_done: bool,
) -> Vec<Value> {
    let mut out = Vec::new();
    for w in waits {
        let ev = w["release_event"].as_str().unwrap_or("");
        let due = w["release_condition_met"] == true || (!is_done && ev == "blocker_change");
        let wid = w["id"].as_str().unwrap_or("");
        let sent = !wid.is_empty()
            && (disp.contains(&(wid.into(), ev.into()))
                || (ev == "manual" && disp.iter().any(|(id, _)| id == wid)));
        if due && !sent {
            out.push(json!({"kind":"unnotified_released_wait","wait_id":w["id"],"waiting_task_id":w["waiter"]["task_id"],"waiting_task_key":w["waiter"]["key"],"waiting_session_id":w["waiter"]["session_id"],"release_event":w["release_event"],"reason":"Wait release condition is met with no wait_notice_send receipt."}));
        }
    }
    out
}

pub(super) fn classify_sessions(
    rows: &[SessionRow],
    activity: &BTreeMap<String, SessionAct>,
) -> SessionBuckets {
    let (mut spec, mut unc, mut excl, mut reasons) = (Vec::new(), Vec::new(), 0, BTreeMap::new());
    for row in rows {
        let act = activity.get(&row.session_id).copied().unwrap_or_default();
        if let Some(reason) = exclusion_reason(row, act) {
            excl += 1;
            *reasons.entry(reason).or_insert(0) += 1;
        } else if let Some(reason) = uncertain_reason(row, act) {
            unc.push(json!({"session_id":row.session_id,"provider":row.provider,"reason":reason,"verification":"uncertain"}));
        } else {
            spec.push(json!({"session_id":row.session_id,"provider":row.provider,"native_conversation_id":row.native_conversation_id,"native_subagent_id":row.native_subagent_id,"machine_id":row.machine_id,"verification":"verified_ticket_only"}));
        }
    }
    (spec, unc, excl, reasons)
}

fn exclusion_reason(r: &SessionRow, (live, open, multi, _, slive): SessionAct) -> Option<&'static str> {
    let owner = r.is_owner || matches!(r.provider.to_ascii_lowercase().as_str(), "owner" | "human");
    [
        (owner, "owner_conversation"),
        (r.is_orchestrator, "shared_orchestrator"),
        (live || slive, "other_live_claim"),
        (open, "other_open_ticket"),
        (multi, "multi_ticket_session"),
        (r.ended && r.closure_confirmed, "already_closed"),
    ]
    .into_iter()
    .find_map(|(c, reason)| c.then_some(reason))
}

fn uncertain_reason(r: &SessionRow, (_, _, _, shared_conv, _): SessionAct) -> Option<&'static str> {
    let no_conv = r
        .native_conversation_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());
    let unknown = !matches!(r.provider.as_str(), "codex" | "claude" | "gemini");
    [
        (r.ended, "ended_without_confirmed_native_closure"),
        (no_conv, "missing_native_conversation_id"),
        (
            r.native_subagent_id.is_none() && shared_conv,
            "shared_parent_conversation_with_subagents",
        ),
        (unknown, "unsupported_provider"),
    ]
    .into_iter()
    .find_map(|(c, reason)| c.then_some(reason))
}

pub(super) fn project_note((mid, body, details, created_at): NoteRow) -> Value {
    let lo = body.to_ascii_lowercase();
    let step = extract_step(&details, &body, &lo);
    let outcome = extract_outcome(&details, &lo);
    let flagged = details.pointer("/closeout_step/host_archive_failed") == Some(&Value::Bool(true))
        || details.get("host_archive_failed") == Some(&Value::Bool(true));
    let failed = flagged
        || (outcome.eq_ignore_ascii_case("failed")
            && (step.to_ascii_lowercase().contains("archive") || lo.contains("archive")));
    let sum = first_str(&details, &["/closeout_step/summary"]).unwrap_or(body.trim());
    let end = sum.floor_char_boundary(240.min(sum.len()));
    json!({"message_id":mid,"step":step,"outcome":outcome,"host_archive_failed":failed,"undoes_verdict":false,"implies_native_process_stopped":false,"summary":&sum[..end],"created_at":created_at})
}

fn first_str<'a>(d: &'a Value, ptrs: &[&str]) -> Option<&'a str> {
    ptrs.iter()
        .find_map(|p| d.pointer(p).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
}

fn match_keyword<'a>(lo: &str, rules: &[(&[&str], &'a str)], default: &'a str) -> String {
    rules
        .iter()
        .find_map(|(ws, out)| ws.iter().any(|w| lo.contains(w)).then_some(*out))
        .unwrap_or(default)
        .to_owned()
}

fn extract_step(details: &Value, body: &str, lo: &str) -> String {
    let ptrs = ["/closeout_step/step", "/closeout_step", "/structured/step"];
    if let Some(s) = first_str(details, &ptrs).or_else(|| body_step_prefix(body)) {
        return s.to_owned();
    }
    match_keyword(
        lo,
        &[
            (&["archive", "thread", "session"], "host_archive"),
            (&["trash", "scratch", "folder"], "local_cleanup"),
        ],
        "closeout_note",
    )
}

fn body_step_prefix(body: &str) -> Option<&str> {
    let t = body.trim_start();
    let rest = if t.len() >= 10 && t[..10].eq_ignore_ascii_case("[closeout]") {
        t[10..].trim_start()
    } else if t.len() >= 9 && t[..9].eq_ignore_ascii_case("closeout:") {
        t[9..].trim_start()
    } else {
        return None;
    };
    let tok = rest.split_once(':')?.0.trim();
    let ok = !tok.is_empty()
        && tok.len() <= 48
        && tok
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    ok.then_some(tok)
}

fn extract_outcome(details: &Value, lo: &str) -> String {
    let ptrs = ["/closeout_step/outcome", "/outcome", "/structured/outcome"];
    if let Some(o) = first_str(details, &ptrs) {
        return o.to_owned();
    }
    match_keyword(
        lo,
        &[
            (&["failed", "error", "refused", "unavailable"], "failed"),
            (&["skipped"], "skipped"),
            (
                &["archived", "deleted", "cleaned", "succeeded"],
                "succeeded",
            ),
        ],
        "recorded",
    )
}

pub(super) fn build_actions(
    (p, t): (&str, &str),
    is_done: bool,
    [ev, uploads, waits, deps, sess]: [bool; 5],
) -> Vec<Value> {
    let kind = if is_done {
        "completion"
    } else {
        "blocker_change"
    };
    [
        (ev, json!({"action":"resolve_evidence_receipts","tool":"attachment_list","arguments":{"project_id":p,"task_id":t}})),
        (uploads, json!({"action":"settle_upload_receipts","route":"service_upload_reconciliation","tool":"task_context","arguments":{"project_id":p,"task_id":t}})),
        (waits, json!({"action":"prepare_wait_notices","tool":"wait_notice_prepare","arguments":{"project_id":p,"source_task_id":t,"event_kind":kind}})),
        (deps, json!({"action":"notify_dependents","tool":"message_send"})),
        (sess, json!({"action":"archive_ticket_sessions","host_procedure":PROCEDURE_REF,"record_result_tool":"message_send","automatic_host_deletion":false})),
    ]
    .into_iter()
    .filter_map(|(on, v)| on.then_some(v))
    .collect()
}

#[cfg(test)]
#[path = "classify_tests.rs"]
mod tests;
