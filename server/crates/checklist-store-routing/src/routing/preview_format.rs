//! Pure recipient preview formatting, deduplication traces, and exclusions (CL-648).

use super::{RecipientCapability, Route, Target};
use checklist_domain::communication::{Audience, message_semantics::DeliveryCapability};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct RoleTrace {
    pub roles: Vec<String>,
    pub reasons: Vec<String>,
}

impl RoleTrace {
    pub fn push(&mut self, role: &str, reason: String) {
        if !self.roles.iter().any(|r| r == role) {
            self.roles.push(role.to_owned());
        }
        if !self.reasons.iter().any(|r| r == &reason) {
            self.reasons.push(reason);
        }
    }
}

#[derive(Default)]
pub struct PreviewTrace {
    pub traces: BTreeMap<String, RoleTrace>,
    pub exclusions: Vec<Value>,
}

impl PreviewTrace {
    pub fn record_explicit(&mut self, session: &str, resolved: &Route) {
        if resolved.targets.contains_key(session) {
            self.traces
                .entry(session.to_owned())
                .or_default()
                .push("recipient", "Explicitly selected session recipient.".into());
            return;
        }
        self.exclusions.push(json!({
            "session_id": session,
            "role": "recipient",
            "reason": "unavailable_or_revoked",
            "state": "excluded",
            "delivery_capability": DeliveryCapability::Unavailable.wire(),
        }));
    }

    pub fn record_subject_target(
        &mut self,
        target: &Target,
        has_reply: bool,
        audience: Audience,
        sender: Option<&str>,
        resolved: &Route,
    ) {
        if sender == Some(target.session.as_str()) {
            self.exclusions.push(json!({
                "session_id": target.session,
                "display": target.display,
                "role": target.role,
                "reason": "sender_excluded",
                "state": "excluded",
            }));
            return;
        }
        if !resolved.targets.contains_key(&target.session) {
            let reason = exclusion_reason(has_reply, audience, target.role);
            self.exclusions.push(json!({
                "session_id": target.session,
                "display": target.display,
                "role": target.role,
                "reason": reason,
                "state": "excluded",
            }));
            return;
        }
        self.traces
            .entry(target.session.clone())
            .or_default()
            .push(target.role, role_reason(target.role));
    }

    pub fn record_stale(&mut self, stale: &Value) {
        self.exclusions.push(json!({
            "session_id": stale["recipient_session_id"],
            "role": "triage_orchestrator",
            "reason": "binding_stale",
            "state": "excluded",
            "detail": stale["reason"],
            "delivery_capability": DeliveryCapability::Unavailable.wire(),
        }));
    }
}

fn exclusion_reason(has_reply: bool, audience: Audience, role: &str) -> &'static str {
    if has_reply {
        "reply_narrowed_to_mentions"
    } else if audience == Audience::Holder && role == "triage_orchestrator" {
        "excluded_by_audience_holder"
    } else if audience == Audience::Orchestrator && role != "triage_orchestrator" {
        "excluded_by_audience_orchestrator"
    } else {
        "excluded_by_route"
    }
}

pub fn project_preview_recipients(
    resolved: &Route,
    traces: &BTreeMap<String, RoleTrace>,
    caps: &BTreeMap<String, RecipientCapability>,
) -> (Vec<Value>, DeliveryCapability) {
    let mut recipients = Vec::with_capacity(resolved.targets.len());
    let mut has_native = false;
    for target in resolved.targets.values() {
        let trace = traces.get(&target.session);
        let roles = trace
            .map(|t| t.roles.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| vec![target.role.to_owned()]);
        let reasons = trace
            .map(|t| t.reasons.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| vec![role_reason(target.role)]);
        let deduplicated = roles.len() > 1 || reasons.len() > 1;
        let (provider, cap, cap_reason) = match caps.get(&target.session) {
            Some(c) => (Some(c.provider.as_str()), c.capability, c.reason),
            None => (
                None,
                DeliveryCapability::Unknown,
                "Host relay capability is unknown; MCP pickup remains authoritative.",
            ),
        };
        if cap == DeliveryCapability::NativeNotificationPossible {
            has_native = true;
        }
        recipients.push(json!({
            "session_id": target.session,
            "display": target.display,
            "provider": provider,
            "authorization_generation": target.generation.to_string(),
            "role": target.role,
            "roles": roles,
            "inclusion_reasons": reasons,
            "deduplicated": deduplicated,
            "delivery_capability": cap.wire(),
            "capability_reason": cap_reason,
            "push_available": false,
        }));
    }
    let overall = if has_native {
        DeliveryCapability::NativeNotificationPossible
    } else {
        DeliveryCapability::PickupOnly
    };
    (recipients, overall)
}

pub fn role_reason(role: &str) -> String {
    match role {
        "handler" => "Current active ticket holder.".into(),
        "registered_child" => "Accepted child subagent of the ticket holder.".into(),
        "triage_orchestrator" => "Active orchestrator of the ticket's Triage.".into(),
        "mention" => "Explicitly @mentioned in note body.".into(),
        "recipient" => "Explicitly selected session recipient.".into(),
        other => format!("Included as {other}."),
    }
}
