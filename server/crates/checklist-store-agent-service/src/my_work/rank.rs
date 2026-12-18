//! Prioritization, message splitting, and next-step recommendation for `my_work` (CL-643).

use super::queries::{ProjectMeta, UnreadMessage};
use checklist_domain::communication::message_semantics::MessagePurpose;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct AssembleInput<'a> {
    pub(super) explicit_project: Option<&'a str>,
    pub(super) projects: BTreeMap<String, ProjectMeta>,
    pub(super) active_claims: Vec<Value>,
    pub(super) active_reviews: Vec<Value>,
    pub(super) eligible_reviews: Vec<Value>,
    pub(super) coordination: Vec<Value>,
    pub(super) messages: Vec<UnreadMessage>,
    pub(super) outstanding_replies: Vec<Value>,
    pub(super) pending_replies_owed: Vec<Value>,
    pub(super) answered_requests: Vec<Value>,
    pub(super) blocked_coworkers: Vec<Value>,
    pub(super) returned_reviews: Vec<Value>,
    pub(super) waits: Vec<Value>,
    pub(super) coordination_waits: Value,
    pub(super) planned_assignments: Vec<Value>,
    pub(super) suggestions: Vec<Value>,
    pub(super) has_more: bool,
    pub(super) next_cursor: Option<String>,
}

pub(super) fn assemble_reply(mut input: AssembleInput<'_>) -> Value {
    let (needs_attention, ordinary, owner_directions, unread_replies) =
        split_messages(&input.messages);
    let mut owed = unread_replies;
    owed.extend(std::mem::take(&mut input.pending_replies_owed));
    let counts = build_counts(
        &input,
        &owner_directions,
        &needs_attention,
        &ordinary,
        owed.len(),
    );
    let mut attention = Vec::new();
    attention.extend(owner_directions);
    attention.extend(std::mem::take(&mut input.answered_requests));
    attention.extend(std::mem::take(&mut input.returned_reviews));
    attention.extend(std::mem::take(&mut input.blocked_coworkers));
    attention.extend(owed);
    attention.sort_by_key(|item| item["priority_rank"].as_i64().unwrap_or(99));

    let recommended = pick_recommended(&attention, &input);
    let scope_projects: Vec<Value> = input
        .projects
        .values()
        .map(|p| json!({"id": p.id, "key_prefix": p.key_prefix, "name": p.name}))
        .collect();
    json!({
        "scope": {
            "project_id": input.explicit_project,
            "explicit_scope": input.explicit_project.is_some(),
            "project_count": scope_projects.len(),
            "projects": scope_projects
        },
        "counts": counts,
        "recommended_next_step": recommended,
        "attention": attention,
        "active_claims": input.active_claims,
        "active_reviews": input.active_reviews,
        "eligible_reviews": input.eligible_reviews,
        "coordination": input.coordination,
        "waits": input.waits,
        "coordination_waits": input.coordination_waits,
        "outstanding_replies": input.outstanding_replies,
        "messages": {
            "needs_attention": needs_attention,
            "ordinary": ordinary,
            "attention_count": counts["unread_messages_attention"],
            "ordinary_count": counts["unread_messages_ordinary"]
        },
        "planned_assignments": input.planned_assignments,
        "eligible_suggestions": {
            "items": input.suggestions,
            "has_more": input.has_more,
            "next_cursor": input.next_cursor
        }
    })
}

fn build_counts(
    input: &AssembleInput<'_>,
    owner_directions: &[Value],
    needs_attention: &[Value],
    ordinary: &[Value],
    owed_replies: usize,
) -> Value {
    let urgent = owner_directions.len()
        + input.answered_requests.len()
        + input.returned_reviews.len()
        + input.blocked_coworkers.len()
        + owed_replies;
    json!({
        "urgent_attention": urgent,
        "owner_directions": owner_directions.len(),
        "answered_requests": input.answered_requests.len(),
        "returned_reviews": input.returned_reviews.len(),
        "blocked_coworkers": input.blocked_coworkers.len(),
        "pending_replies_owed": owed_replies,
        "outstanding_replies": input.outstanding_replies.len(),
        "active_claims": input.active_claims.len(),
        "active_reviews": input.active_reviews.len(),
        "eligible_reviews": input.eligible_reviews.len(),
        "coordination_triages": input.coordination.len(),
        "waits": input.waits.len(),
        "coordination_waits_outgoing": input.coordination_waits["outgoing"].as_array().map_or(0, Vec::len),
        "coordination_waits_incoming": input.coordination_waits["incoming"].as_array().map_or(0, Vec::len),
        "planned_assignments": input.planned_assignments.len(),
        "eligible_suggestions": input.suggestions.len(),
        "unread_messages_attention": needs_attention.len(),
        "unread_messages_ordinary": ordinary.len()
    })
}

fn split_messages(messages: &[UnreadMessage]) -> (Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>) {
    let (mut attention_msgs, mut ordinary_msgs, mut owner_dirs, mut owed_replies) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for msg in messages {
        let is_owner_dir = msg.origin == "human_ui" || msg.kind == "direction";
        let purpose_attn = msg
            .purpose
            .as_deref()
            .and_then(MessagePurpose::from_wire)
            .is_some_and(MessagePurpose::is_attention);
        let needs_attn = is_owner_dir || msg.requires_action || msg.expects_reply || purpose_attn;
        let read_route = json!({"tool": "session_inbox", "kind": "read", "arguments": {"project_id": msg.project_id, "delivery_id": msg.delivery_id}});
        let row = json!({
            "delivery_id": msg.delivery_id,
            "message_id": msg.message_id,
            "project_id": msg.project_id,
            "task_id": msg.task_id,
            "key": msg.task_key,
            "title": msg.task_title,
            "triage_id": msg.triage_id,
            "origin": msg.origin,
            "kind": msg.kind,
            "purpose": msg.purpose,
            "action_requested": msg.action_requested,
            "expects_reply": msg.expects_reply,
            "requires_action": msg.requires_action,
            "recipient_role": msg.recipient_role,
            "created_at": msg.created_at,
            "excerpt": msg.excerpt,
            "attention_level": if needs_attn { "needs_attention" } else { "ordinary" },
            "read_route": read_route,
            "next_action": {"tool": "message_ack", "kind": "command", "arguments": {"project_id": msg.project_id, "delivery_id": msg.delivery_id}}
        });
        if is_owner_dir {
            owner_dirs.push(owner_direction_item(msg));
        } else if msg.expects_reply {
            owed_replies.push(expected_reply_item(msg));
        }
        if needs_attn {
            attention_msgs.push(row);
        } else {
            ordinary_msgs.push(row);
        }
    }
    (attention_msgs, ordinary_msgs, owner_dirs, owed_replies)
}

fn owner_direction_item(msg: &UnreadMessage) -> Value {
    let next = msg.task_id.as_deref().map_or_else(
        || json!({"tool": "session_inbox", "kind": "read", "arguments": {"project_id": msg.project_id, "delivery_id": msg.delivery_id}}),
        |tid| json!({"tool": "task_context", "kind": "read", "arguments": {"project_id": msg.project_id, "task_id": tid}}),
    );
    json!({
        "kind": "owner_direction",
        "priority_rank": 1,
        "project_id": msg.project_id,
        "task_id": msg.task_id,
        "key": msg.task_key,
        "title": msg.task_title.clone().unwrap_or_else(|| "Owner direction".into()),
        "delivery_id": msg.delivery_id,
        "message_id": msg.message_id,
        "excerpt": msg.excerpt,
        "responsible_role": msg.recipient_role.as_deref().unwrap_or("implementer"),
        "reason": "Unread owner direction requires review and acknowledgment.",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": msg.project_id, "delivery_id": msg.delivery_id}},
        "next_action": next
    })
}

fn expected_reply_item(msg: &UnreadMessage) -> Value {
    let mut reply_args = json!({"project_id": msg.project_id, "reply_to": msg.message_id});
    if let Some(ref tid) = msg.task_id {
        reply_args["task_id"] = json!(tid);
    } else if let Some(ref tr) = msg.triage_id {
        reply_args["triage_id"] = json!(tr);
    }
    json!({
        "kind": "expected_reply",
        "priority_rank": 5,
        "project_id": msg.project_id,
        "delivery_id": msg.delivery_id,
        "message_id": msg.message_id,
        "task_id": msg.task_id,
        "key": msg.task_key,
        "title": msg.task_title.clone().unwrap_or_else(|| "Expected reply".into()),
        "triage_id": msg.triage_id,
        "purpose": msg.purpose,
        "action_requested": msg.action_requested,
        "excerpt": msg.excerpt,
        "responsible_role": msg.recipient_role.as_deref().unwrap_or("recipient"),
        "reason": "Unread message expects a linked reply.",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": msg.project_id, "delivery_id": msg.delivery_id}},
        "next_action": {"tool": "message_send", "kind": "command", "arguments": reply_args}
    })
}

fn pick_recommended(attention: &[Value], input: &AssembleInput<'_>) -> Value {
    let resume_triage = input
        .coordination
        .iter()
        .find(|t| t["recovery_required"] == true);
    let planned_ready = input
        .planned_assignments
        .iter()
        .find(|p| p["pickup_eligible"] == true);
    let chosen = attention
        .first()
        .or(resume_triage)
        .or_else(|| input.active_claims.first())
        .or_else(|| input.active_reviews.first())
        .or_else(|| input.eligible_reviews.first())
        .or(planned_ready)
        .or_else(|| input.suggestions.first());
    match chosen {
        Some(item) => json!({
            "kind": item["kind"].as_str().or(item["claim_state"].as_str()).unwrap_or("work"),
            "project_id": item["project_id"],
            "task_id": item["task_id"],
            "key": item["key"],
            "title": item["title"].as_str().or(item["name"].as_str()),
            "responsible_role": item["responsible_role"],
            "reason": item["reason"],
            "next_action": item["next_action"]
        }),
        None => json!({
            "kind": "idle",
            "responsible_role": "none",
            "reason": "No active claims, urgent attention items, or eligible tickets in scope.",
            "next_action": null
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: &str, origin: &str, kind: &str, requires_action: bool) -> UnreadMessage {
        UnreadMessage {
            delivery_id: format!("del-{id}"),
            message_id: format!("msg-{id}"),
            project_id: "p1".into(),
            task_id: Some("t1".into()),
            task_key: Some("CL-1".into()),
            task_title: Some("Ticket 1".into()),
            triage_id: None,
            origin: origin.into(),
            kind: kind.into(),
            requires_action,
            recipient_role: Some("implementer".into()),
            purpose: None,
            action_requested: None,
            expects_reply: false,
            created_at: "2026-12-17T00:00:00Z".into(),
            excerpt: "body".into(),
        }
    }

    #[test]
    fn prioritizes_owner_directions_above_claims_and_separates_planned_and_suggestions() {
        let reply = assemble_reply(AssembleInput {
            explicit_project: Some("p1"),
            projects: BTreeMap::from([(
                "p1".into(),
                ProjectMeta {
                    id: "p1".into(),
                    key_prefix: "CL".into(),
                    name: "Checklist".into(),
                    policy_revision: 9,
                },
            )]),
            active_claims: vec![
                json!({"claim_state": "active_claim", "project_id": "p1", "task_id": "t2", "key": "CL-2", "title": "Claimed", "responsible_role": "implementer", "reason": "held", "next_action": {"tool": "task_context"}}),
            ],
            active_reviews: vec![],
            eligible_reviews: vec![],
            coordination: vec![],
            messages: vec![
                msg("1", "agent", "note", false),
                msg("2", "human_ui", "direction", true),
            ],
            outstanding_replies: vec![],
            pending_replies_owed: vec![],
            answered_requests: vec![
                json!({"kind": "answered_request", "priority_rank": 2, "project_id": "p1", "task_id": "t3", "key": "CL-3", "title": "Answered", "responsible_role": "implementer", "reason": "answered", "next_action": {"tool": "task_context"}}),
            ],
            blocked_coworkers: vec![
                json!({"kind": "blocked_coworker", "priority_rank": 4, "project_id": "p1", "task_id": "t4", "key": "CL-4", "title": "Blocked", "responsible_role": "coordinator", "reason": "waiting", "next_action": {"tool": "task_context"}}),
            ],
            returned_reviews: vec![
                json!({"kind": "returned_review", "priority_rank": 3, "project_id": "p1", "task_id": "t5", "key": "CL-5", "title": "Returned", "responsible_role": "implementer", "reason": "returned", "next_action": {"tool": "task_context"}}),
            ],
            waits: vec![],
            coordination_waits: json!({"outgoing": [], "incoming": []}),
            planned_assignments: vec![
                json!({"claim_state": "planned_unclaimed", "project_id": "p1", "task_id": "t6", "key": "CL-6", "title": "Planned", "pickup_eligible": true, "responsible_role": "implementer", "reason": "planned", "next_action": {"tool": "work_claim"}}),
            ],
            suggestions: vec![
                json!({"claim_state": "unclaimed_suggestion", "project_id": "p1", "task_id": "t7", "key": "CL-7", "title": "Suggested", "responsible_role": "implementer", "reason": "ready", "next_action": {"tool": "work_claim"}}),
            ],
            has_more: false,
            next_cursor: None,
        });
        assert_eq!(reply["recommended_next_step"]["kind"], "owner_direction");
        assert_eq!(reply["attention"][0]["kind"], "owner_direction");
        assert_eq!(reply["attention"][1]["kind"], "answered_request");
        assert_eq!(reply["attention"][2]["kind"], "returned_review");
        assert_eq!(reply["attention"][3]["kind"], "blocked_coworker");
        assert_eq!(reply["messages"]["attention_count"], 1);
        assert_eq!(reply["messages"]["ordinary_count"], 1);
        assert_eq!(reply["active_claims"][0]["claim_state"], "active_claim");
        assert_eq!(reply["planned_assignments"][0]["claim_state"], "planned_unclaimed");
        assert_eq!(reply["eligible_suggestions"]["items"][0]["claim_state"], "unclaimed_suggestion");
    }

    #[test]
    fn empty_queue_returns_idle_next_step() {
        let reply = assemble_reply(AssembleInput {
            explicit_project: None,
            projects: BTreeMap::new(),
            active_claims: vec![],
            active_reviews: vec![],
            eligible_reviews: vec![],
            coordination: vec![],
            messages: vec![],
            outstanding_replies: vec![],
            pending_replies_owed: vec![],
            answered_requests: vec![],
            blocked_coworkers: vec![],
            returned_reviews: vec![],
            waits: vec![],
            coordination_waits: json!({"outgoing": [], "incoming": []}),
            planned_assignments: vec![],
            suggestions: vec![],
            has_more: false,
            next_cursor: None,
        });
        assert_eq!(reply["recommended_next_step"]["kind"], "idle");
        assert!(reply["recommended_next_step"]["next_action"].is_null());
    }
}
