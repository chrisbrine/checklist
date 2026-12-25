mod sanitize;

use sanitize::{clean_opt, sanitize_excerpt};
use serde::{Deserialize, Serialize};

/// Request header sent by container hosts that accept `wake.context` fields
/// on `GET /v1/host/deliveries/hints`. Omitting this header preserves the exact
/// legacy 4-field `wake` payload for deployed hosts with `deny_unknown_fields`.
pub const WAKE_CONTEXT_HEADER: &str = "checklist-hint-wake-context";
pub const WAKE_CONTEXT_VERSION: &str = "1";
pub const CONTAINER_HINT_SSE_LIMIT: usize = 8192;

const MAX_PROJECT_NAME_BYTES: usize = 80;
const MAX_SUBJECT_KEY_BYTES: usize = 32;
const MAX_SUBJECT_TITLE_BYTES: usize = 160;
const MAX_AUTHOR_BYTES: usize = 100;
const MAX_ROLE_BYTES: usize = 40;
const MAX_LABEL_BYTES: usize = 180;
const MAX_BODY_EXCERPT_BYTES: usize = 400;
const MAX_BODY_EXCERPT_LINES: usize = 4;
const MAX_ID_BYTES: usize = 64;
const MAX_ACTION_REQUESTED_BYTES: usize = 240;
const MAX_NOTIFICATION_REF_BYTES: usize = 256;

/// Structured, bounded, sanitized note context carried inside `wake.context`
/// when a container host opts in via `WAKE_CONTEXT_HEADER`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct WakeContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_excerpt: Option<String>,
    #[serde(default)]
    pub body_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_requested: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expects_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_ref: Option<String>,
}

/// Raw database row fields projected by `hints.sql` for a container wake.
#[derive(Deserialize)]
pub struct WakeContextRaw {
    project_name: Option<String>,
    subject_kind: Option<String>,
    subject_key: Option<String>,
    subject_title: Option<String>,
    origin: Option<String>,
    kind: Option<String>,
    #[serde(default)]
    requires_action: bool,
    protected_notice: Option<String>,
    #[serde(default)]
    has_delivery_notice: bool,
    #[serde(default)]
    has_triage_takeover: bool,
    author_display: Option<String>,
    recipient_role: Option<String>,
    recipient_label: Option<String>,
    body_prefix: Option<String>,
    #[serde(default)]
    body_longer: bool,
}

impl WakeContextRaw {
    pub fn into_context(self) -> WakeContext {
        let origin_raw = self.origin.as_deref().unwrap_or("");
        let kind_raw = self.kind.as_deref().unwrap_or("note");
        let notice_kind = classify_notice_kind(
            origin_raw,
            kind_raw,
            self.requires_action,
            self.protected_notice.as_deref(),
            (
                self.has_delivery_notice,
                self.has_triage_takeover,
                self.recipient_role.as_deref(),
            ),
        );
        WakeContext {
            project_name: self.project_name,
            subject_kind: self.subject_kind,
            subject_key: self.subject_key,
            subject_title: self.subject_title,
            notice_kind: Some(notice_kind.to_owned()),
            origin: Some(wire_origin(origin_raw).to_owned()),
            author_display: self.author_display,
            recipient_role: self.recipient_role,
            recipient_label: self.recipient_label,
            body_excerpt: self.body_prefix,
            body_truncated: self.body_longer,
            ..WakeContext::default()
        }
        .sanitized()
    }
}

impl WakeContext {
    /// Return a sanitized, strictly bounded copy safe for inclusion in JSON
    /// hints and plain-text T3 wake messages.
    pub fn sanitized(&self) -> Self {
        let (body_excerpt, body_truncated) = match self.body_excerpt.as_deref() {
            Some(body) => sanitize_excerpt(
                body,
                self.body_truncated,
                MAX_BODY_EXCERPT_BYTES,
                MAX_BODY_EXCERPT_LINES,
            ),
            None => (None, self.body_truncated),
        };
        Self {
            project_name: clean_opt(self.project_name.as_deref(), MAX_PROJECT_NAME_BYTES),
            subject_kind: clean_opt(self.subject_kind.as_deref(), 16),
            subject_key: clean_opt(self.subject_key.as_deref(), MAX_SUBJECT_KEY_BYTES),
            subject_title: clean_opt(self.subject_title.as_deref(), MAX_SUBJECT_TITLE_BYTES),
            notice_kind: clean_opt(self.notice_kind.as_deref(), 32),
            origin: clean_opt(self.origin.as_deref(), 24),
            author_display: clean_opt(self.author_display.as_deref(), MAX_AUTHOR_BYTES),
            recipient_role: clean_opt(self.recipient_role.as_deref(), MAX_ROLE_BYTES),
            recipient_label: clean_opt(self.recipient_label.as_deref(), MAX_LABEL_BYTES),
            body_excerpt,
            body_truncated,
            project_id: clean_opt(self.project_id.as_deref(), MAX_ID_BYTES),
            delivery_id: clean_opt(self.delivery_id.as_deref(), MAX_ID_BYTES),
            message_id: clean_opt(self.message_id.as_deref(), MAX_ID_BYTES),
            purpose: clean_opt(self.purpose.as_deref(), 32),
            action_requested: clean_opt(
                self.action_requested.as_deref(),
                MAX_ACTION_REQUESTED_BYTES,
            ),
            expects_reply: self.expects_reply,
            notification_ref: self
                .notification_ref
                .as_deref()
                .filter(|token| {
                    !token.is_empty()
                        && token.len() <= MAX_NOTIFICATION_REF_BYTES
                        && token
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                })
                .map(str::to_owned),
        }
    }
}

fn wire_origin(origin: &str) -> &'static str {
    match origin {
        "owner_verified" | "human_ui" => "human_ui",
        "agent" => "agent",
        "system" => "system",
        _ => "unknown",
    }
}

fn classify_notice_kind(
    origin: &str,
    kind: &str,
    requires_action: bool,
    protected_notice: Option<&str>,
    flags: (bool, bool, Option<&str>),
) -> &'static str {
    if let Some(protected) = classify_protected(protected_notice) {
        return protected;
    }
    let (has_delivery_notice, has_triage_takeover, recipient_role) = flags;
    if has_delivery_notice {
        return "delivery_notice";
    }
    if has_triage_takeover || recipient_role == Some("prior_orchestrator") {
        return "takeover";
    }
    if matches!(origin, "owner_verified" | "human_ui") && requires_action {
        return "owner_direction";
    }
    classify_message_kind(origin, kind)
}

fn classify_protected(protected_notice: Option<&str>) -> Option<&'static str> {
    Some(match protected_notice? {
        "human_request_answer" => "human_request_answer",
        "verdict" => "review_verdict",
        "takeover" => "takeover",
        "handoff" => "handoff",
        "work_health" => "work_health",
        _ => return None,
    })
}

fn classify_message_kind(origin: &str, kind: &str) -> &'static str {
    match kind {
        "correction" => "correction",
        "retraction" => "retraction",
        "question" => "question",
        "finding" => "finding",
        "handoff" => "handoff",
        _ => match origin {
            "owner_verified" | "human_ui" => "owner_note",
            "agent" => "agent_note",
            "system" => "system_note",
            _ => "note",
        },
    }
}

#[cfg(test)]
mod tests;
