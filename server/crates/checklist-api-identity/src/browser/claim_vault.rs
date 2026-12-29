//! Bounded, session-bound server-side vault for browser-owner work claim tokens (CL-1034).
//!
//! `owner_native` strips `claim_token` from every browser receipt so the ephemeral secret
//! never crosses to browser JavaScript. Storing it here keyed by `(session, project_id, attempt_id)`
//! allows the same authenticated browser session to execute `work_checkpoint`, `work_validate`,
//! `work_scope_adjust`, `work_release`, and `work_submit` while refusing cross-session reuse.

use serde_json::Value;
use std::{collections::VecDeque, sync::Mutex};

const MAX_ENTRIES: usize = 256;

#[derive(Default)]
pub(crate) struct BrowserClaimVault(Mutex<VecDeque<VaultEntry>>);

struct VaultEntry {
    session: String,
    project: String,
    attempt: String,
    token: String,
}

impl BrowserClaimVault {
    pub(crate) fn get(&self, session: &str, project: &str, attempt: &str) -> Option<String> {
        let entries = self.0.lock().expect("browser claim vault lock");
        entries
            .iter()
            .find(|e| e.session == session && e.project == project && e.attempt == attempt)
            .map(|e| e.token.clone())
    }

    pub(crate) fn put(&self, session: &str, project: &str, attempt: &str, token: &str) {
        if token.len() != 64 || project.is_empty() || attempt.is_empty() {
            return;
        }
        let mut entries = self.0.lock().expect("browser claim vault lock");
        if let Some(pos) = entries
            .iter()
            .position(|e| e.session == session && e.project == project && e.attempt == attempt)
        {
            entries.remove(pos);
        }
        if entries.len() >= MAX_ENTRIES {
            entries.pop_front();
        }
        entries.push_back(VaultEntry {
            session: session.to_owned(),
            project: project.to_owned(),
            attempt: attempt.to_owned(),
            token: token.to_owned(),
        });
    }

    pub(crate) fn remove(&self, session: &str, project: &str, attempt: &str) {
        let mut entries = self.0.lock().expect("browser claim vault lock");
        entries.retain(|e| !(e.session == session && e.project == project && e.attempt == attempt));
    }

    /// Capture any freshly minted `claim_token`(s) from a successful command response
    /// before `strip_forbidden` removes them from the browser-facing receipt.
    pub(crate) fn capture_from_reply(
        &self,
        session: &str,
        fallback_project: Option<&str>,
        data: &Value,
    ) {
        let Some(obj) = data.as_object() else {
            return;
        };
        let Some(project) = obj
            .get("project_id")
            .and_then(Value::as_str)
            .or(fallback_project)
        else {
            return;
        };
        self.capture_item(session, project, obj);
        let Some(claims) = obj.get("claims").and_then(Value::as_array) else {
            return;
        };
        for item in claims.iter().filter_map(Value::as_object) {
            self.capture_item(session, project, item);
        }
    }

    fn capture_item(
        &self,
        session: &str,
        project: &str,
        item: &serde_json::Map<String, Value>,
    ) {
        if let (Some(attempt), Some(token)) = (
            item.get("id").and_then(Value::as_str),
            item.get("claim_token").and_then(Value::as_str),
        ) {
            self.put(session, project, attempt, token);
        }
    }
}

/// Extract the target `attempt_id` referenced by a work attempt command payload.
pub(crate) fn target_attempt_id(args: &Value) -> Option<&str> {
    args.get("attempt_id")
        .and_then(Value::as_str)
        .or_else(|| args.pointer("/payload/attempt_id").and_then(Value::as_str))
}

/// Look up a vaulted token for `GET /v1/queries/work_validate?project_id=...&filter={"payload":{...}}`.
pub(crate) fn lookup_validate_query(
    vault: &BrowserClaimVault,
    session: &str,
    path: &str,
    query: Option<&str>,
) -> Option<String> {
    use checklist_domain::browser_write::decode_form_component;
    if path != "/v1/queries/work_validate" {
        return None;
    }
    let (mut project, mut payload, mut filter) = (None, None, None);
    for item in query?.split('&') {
        let (k, v) = item.split_once('=').unwrap_or((item, ""));
        match decode_form_component(k).as_deref() {
            Some("project_id") => project = decode_form_component(v),
            Some("payload") => payload = decode_form_component(v),
            Some("filter") => filter = decode_form_component(v),
            _ => {}
        }
    }
    let decoded_filter = filter
        .as_deref()
        .and_then(checklist_domain::media_authoring::decode_query_filter)
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let raw = decoded_filter.as_deref().or(filter.as_deref()).or(payload.as_deref())?;
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let attempt = parsed
        .pointer("/payload/attempt_id")
        .or_else(|| parsed.get("attempt_id"))
        .and_then(Value::as_str)?;
    vault.get(session, project.as_deref()?, attempt)
}
