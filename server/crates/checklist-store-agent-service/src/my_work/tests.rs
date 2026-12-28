//! Pure unit tests for `my_work` urgent-first ranking, filtering, deduplication,
//! lower-bound counts, continuations, and honest idle reporting (CL-643, CL-721).

mod completeness_tests;
mod earlier_session_tests;
mod next_actions_tests;

use super::cursor::{ContinuationSigner, DeliveryWatermark, MyWorkCursor};
use super::delivery::{DeliveryRow, ScannedDeliveries, prepare_deliveries};
use super::queries::{PagedValues, ProjectMeta};
use super::rank::{AssembleInput, assemble_reply};
use crate::agents::page::Page;
use serde_json::json;
use std::collections::BTreeMap;
use time::OffsetDateTime;

const KEY: [u8; 32] = [7u8; 32];

fn ts(secs: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_766_000_000 + secs).unwrap()
}

fn row(id: &str, secs: i64, origin: &str, kind: &str, requires_action: bool) -> DeliveryRow {
    let created_at = format!("2026-12-17T00:00:{:02}Z", secs % 60);
    let delivery_id = format!("del-{id}");
    let message_id = format!("msg-{id}");
    let fields = json!({
        "delivery_id": delivery_id, "message_id": message_id, "project_id": "p1",
        "task_id": "t1", "key": "CL-1", "title": "Ticket 1", "triage_id": null,
        "origin": origin, "kind": kind, "purpose": null, "action_requested": null,
        "requires_action": requires_action, "recipient_role": "handler",
        "created_at": created_at, "excerpt": format!("body-{id}"),
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": "p1", "delivery_id": delivery_id}}
    });
    DeliveryRow {
        delivery_id,
        message_id,
        project_id: "p1".into(),
        origin: origin.into(),
        kind: kind.into(),
        requires_action,
        addressed: false,
        recipient_role: Some("handler".into()),
        reply_role: None,
        delivery_state: "queued".into(),
        acknowledged: false,
        purpose: None,
        expected_response: None,
        raw_created_at: ts(secs),
        has_recipient_grant: true,
        recipient_grant_gen: Some("1".into()),
        visible: true,
        fields,
    }
}

fn make_page(limit: u8, cursor: Option<&str>) -> Page {
    Page::new(
        &KEY,
        &json!({"kind": "my_work", "session": "s1", "limit": limit}),
        limit,
        cursor,
    )
    .unwrap()
}

fn base_input<'a>(
    page: &'a Page,
    limit: u8,
    queued: ScannedDeliveries,
    acked: ScannedDeliveries,
) -> AssembleInput<'a> {
    let grants = BTreeMap::from([("p1".into(), 1i64)]);
    let deliveries = prepare_deliveries(queued, acked, "s1", &grants);
    AssembleInput {
        explicit_project: Some("p1"),
        limit: usize::from(limit),
        total_authorized_projects: 1,
        projects_truncated: false,
        projects: BTreeMap::from([(
            "p1".into(),
            ProjectMeta {
                id: "p1".into(),
                key_prefix: "CL".into(),
                name: "Checklist".into(),
            },
        )]),
        paged: BTreeMap::new(),
        deliveries,
        coordination_waits: json!({"outgoing": [], "incoming": []}),
        base_cursor: MyWorkCursor::open(page).unwrap(),
        signer: ContinuationSigner {
            page,
            explicit_project: Some("p1"),
            limit,
            include_suggestions: true,
        },
    }
}

fn pv(items: Vec<serde_json::Value>) -> PagedValues {
    PagedValues {
        items,
        has_more: false,
        next_offset: 0,
    }
}

#[test]
fn prioritizes_owner_directions_above_claims_and_separates_planned_and_suggestions() {
    let page = make_page(20, None);
    let queued = ScannedDeliveries {
        rows: vec![
            row("1", 20, "agent", "note", false),
            row("2", 10, "human_ui", "direction", true),
        ],
        scanned_count: 2,
        scan_truncated: false,
        last_watermark: Some(DeliveryWatermark::new(ts(10), "del-2".into(), "p1".into())),
    };
    let mut input = base_input(&page, 20, queued, ScannedDeliveries::default());
    input.paged.insert(
        "active_claims",
        pv(vec![
            json!({"claim_state": "active_claim", "project_id": "p1", "task_id": "t2", "key": "CL-2", "title": "Claimed", "responsible_role": "implementer", "reason": "held", "next_action": {"tool": "task_context"}}),
        ]),
    );
    input.paged.insert(
        "answered_requests",
        pv(vec![
            json!({"kind": "answered_request", "priority_rank": 2, "project_id": "p1", "task_id": "t3", "key": "CL-3", "title": "Answered", "responsible_role": "implementer", "reason": "answered", "next_action": {"tool": "task_context"}}),
        ]),
    );
    input.paged.insert(
        "returned_reviews",
        pv(vec![
            json!({"kind": "returned_review", "priority_rank": 3, "project_id": "p1", "task_id": "t5", "key": "CL-5", "title": "Returned", "responsible_role": "implementer", "reason": "returned", "next_action": {"tool": "task_context"}}),
        ]),
    );
    input.paged.insert(
        "blocked_coworkers",
        pv(vec![
            json!({"kind": "blocked_coworker", "priority_rank": 4, "project_id": "p1", "task_id": "t4", "key": "CL-4", "title": "Blocked", "responsible_role": "coordinator", "reason": "waiting", "next_action": {"tool": "task_context"}}),
        ]),
    );
    input.paged.insert(
        "planned_assignments",
        pv(vec![
            json!({"claim_state": "planned_unclaimed", "project_id": "p1", "task_id": "t6", "key": "CL-6", "title": "Planned", "pickup_eligible": true, "responsible_role": "implementer", "reason": "planned", "next_action": {"tool": "work_claim"}}),
        ]),
    );
    input.paged.insert(
        "eligible_suggestions",
        pv(vec![
            json!({"claim_state": "unclaimed_suggestion", "project_id": "p1", "task_id": "t7", "key": "CL-7", "title": "Suggested", "responsible_role": "implementer", "reason": "ready", "next_action": {"tool": "work_claim"}}),
        ]),
    );

    let reply = assemble_reply(input).unwrap();
    assert_eq!(reply["recommended_next_step"]["kind"], "owner_direction");
    assert_eq!(reply["recommended_next_step"]["complete"], true);
    assert_eq!(reply["attention"][0]["kind"], "owner_direction");
    assert_eq!(reply["attention"][1]["kind"], "answered_request");
    assert_eq!(reply["attention"][2]["kind"], "returned_review");
    assert_eq!(reply["attention"][3]["kind"], "blocked_coworker");
    assert_eq!(reply["messages"]["attention_count"], 1);
    assert_eq!(reply["messages"]["ordinary_count"], 1);
    assert_eq!(reply["completeness"]["complete"], true);
    assert_eq!(reply["completeness"]["urgent_candidates_unchecked"], false);
}

#[test]
fn owner_direction_survives_45_newer_routine_updates_and_exposes_ordinary_continuation() {
    let page = make_page(20, None);
    let mut rows: Vec<DeliveryRow> = (1..=45)
        .rev()
        .map(|i| row(&format!("r{i}"), i + 10, "agent", "note", false))
        .collect();
    rows.push(row("dir-old", 1, "human_ui", "direction", true));
    let queued = ScannedDeliveries {
        scanned_count: rows.len(),
        scan_truncated: false,
        last_watermark: Some(DeliveryWatermark::new(
            ts(1),
            "del-dir-old".into(),
            "p1".into(),
        )),
        rows,
    };
    let reply =
        assemble_reply(base_input(&page, 20, queued, ScannedDeliveries::default())).unwrap();
    assert_flood_reply_basics(&reply);
    assert_flood_reply_continuation(&reply);
}

fn assert_flood_reply_basics(reply: &serde_json::Value) {
    assert_eq!(reply["recommended_next_step"]["kind"], "owner_direction");
    assert_eq!(reply["attention"][0]["message_id"], "msg-dir-old");
    assert_eq!(reply["counts"]["owner_directions"], 1);
    assert_eq!(reply["counts"]["unread_messages_attention"], 1);
    assert_eq!(reply["counts"]["unread_messages_ordinary"], 45);
    assert_eq!(
        reply["messages"]["needs_attention"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(reply["messages"]["ordinary"].as_array().unwrap().len(), 20);
}

fn assert_flood_reply_continuation(reply: &serde_json::Value) {
    assert_eq!(reply["messages"]["ordinary_has_more"], true);
    assert_eq!(reply["messages"]["ordinary_is_lower_bound"], false);
    assert!(reply["messages"]["ordinary_next_cursor"].as_str().is_some());
    assert_eq!(reply["sections"]["ordinary_messages"]["exact"], true);
    assert_eq!(reply["sections"]["ordinary_messages"]["count"], 45);
    assert_eq!(reply["sections"]["ordinary_messages"]["returned"], 20);
    assert_eq!(
        reply["sections"]["ordinary_messages"]["continuation"]["tool"],
        "my_work"
    );
    assert_eq!(reply["completeness"]["lower_bound_counts"], json!([]));
    assert_eq!(reply["completeness"]["urgent_candidates_unchecked"], false);
}

#[test]
fn filters_grant_role_and_reply_obligation_before_limits_and_dedups_only_repeated_roles() {
    let page = make_page(10, None);
    let (queued, acked) = build_filter_and_dedup_fixture();
    let reply = assemble_reply(base_input(&page, 10, queued, acked)).unwrap();
    assert_filter_and_dedup_reply(&reply);
}

fn with_ids(mut r: DeliveryRow, delivery_id: &str, message_id: &str, role: &str) -> DeliveryRow {
    r.delivery_id = delivery_id.into();
    r.message_id = message_id.into();
    r.recipient_role = Some(role.into());
    r.fields["delivery_id"] = json!(delivery_id);
    r.fields["message_id"] = json!(message_id);
    r.fields["recipient_role"] = json!(role);
    r.fields["read_route"]["arguments"]["delivery_id"] = json!(delivery_id);
    r
}

fn build_filter_and_dedup_fixture() -> (ScannedDeliveries, ScannedDeliveries) {
    let mut stale_grant = row("stale", 90, "human_ui", "direction", true);
    stale_grant.recipient_grant_gen = Some("999".into());
    let mut null_grant = row("null-grant", 85, "human_ui", "direction", true);
    null_grant.has_recipient_grant = true;
    null_grant.recipient_grant_gen = None;
    let dup_q = with_ids(
        row("dup", 80, "human_ui", "direction", true),
        "del-dup-q",
        "msg-dup",
        "handler",
    );
    let mut dup_a = with_ids(dup_q.clone(), "del-dup-a", "msg-dup", "handler");
    dup_a.delivery_state = "acknowledged".into();
    dup_a.acknowledged = true;

    let mut dual_h = with_ids(
        row("dual", 70, "human_ui", "direction", true),
        "del-dual-h",
        "msg-dual",
        "handler",
    );
    dual_h.expected_response = Some(json!({
        "state": "pending", "sender_session_id": "other", "responsible_role": "handler",
        "recipients": [{"session_id": "s1", "role": "handler", "state": "pending"}],
    }));
    let dual_o = with_ids(
        dual_h.clone(),
        "del-dual-o",
        "msg-dual",
        "triage_orchestrator",
    );

    let acked_rows = build_acked_reply_fixture(dup_a);
    let queued = ScannedDeliveries {
        rows: vec![stale_grant, null_grant, dup_q, dual_h, dual_o],
        scanned_count: 5,
        scan_truncated: false,
        last_watermark: None,
    };
    let acked = ScannedDeliveries {
        scanned_count: acked_rows.len(),
        scan_truncated: false,
        last_watermark: None,
        rows: acked_rows,
    };
    (queued, acked)
}

fn build_acked_reply_fixture(dup_a: DeliveryRow) -> Vec<DeliveryRow> {
    let mut out = vec![dup_a];
    for i in 1..=10 {
        let mut r = row(&format!("nonowed-{i}"), 60 - i, "agent", "note", false);
        r.delivery_state = "acknowledged".into();
        r.acknowledged = true;
        r.recipient_role = Some("triage_orchestrator".into());
        r.expected_response = Some(json!({
            "state": "partially_answered", "sender_session_id": "other", "responsible_role": "handler",
            "recipients": [
                {"session_id": "s2", "role": "handler", "state": "pending"},
                {"session_id": "s1", "role": "triage_orchestrator", "state": "answered"},
            ],
        }));
        out.push(r);
    }
    let mut owed = row("owed", 5, "agent", "note", false);
    owed.delivery_state = "acknowledged".into();
    owed.acknowledged = true;
    owed.expected_response = Some(json!({
        "state": "pending", "sender_session_id": "other", "responsible_role": "handler",
        "recipients": [{"session_id": "s1", "role": "handler", "state": "pending"}],
    }));
    out.push(owed);
    out
}

fn assert_filter_and_dedup_reply(reply: &serde_json::Value) {
    assert!(!reply.to_string().contains("msg-null-grant"), "{reply}");
    assert_eq!(reply["counts"]["owner_directions"], 3, "{reply}");
    assert_eq!(reply["counts"]["pending_replies_owed"], 2, "{reply}");
    let attn = reply["attention"].as_array().unwrap();
    let dup_dir = attn
        .iter()
        .find(|i| i["kind"] == "owner_direction" && i["message_id"] == "msg-dup")
        .unwrap();
    assert_eq!(dup_dir["delivery_count"], 2);
    assert_eq!(dup_dir["delivery_id"], "del-dup-q");
    assert_eq!(dup_dir["acknowledged"], false);
    assert!(attn.iter().any(|i| i["kind"] == "expected_reply"
        && i["message_id"] == "msg-dual"
        && i["responsible_role"] == "handler"));
    assert!(!attn.iter().any(|i| i["kind"] == "expected_reply"
        && i["message_id"] == "msg-dual"
        && i["responsible_role"] == "triage_orchestrator"));
    assert!(attn.iter().any(|i| i["kind"] == "expected_reply"
        && i["message_id"] == "msg-owed"
        && i["acknowledged"] == true));
    assert!(
        reply["messages"]["needs_attention"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["message_id"] == "msg-owed" && m["acknowledged"] == true)
    );
}

#[test]
fn my_work_query_omits_suggestions_by_default_and_honors_explicit_opt_in() {
    assert!(
        !super::MyWorkQuery::from_args(&json!({}))
            .unwrap()
            .include_suggestions
    );
    assert!(
        !super::MyWorkQuery::from_args(&json!({"project_id": "p1"}))
            .unwrap()
            .include_suggestions
    );
    assert!(
        super::MyWorkQuery::from_args(&json!({"include_suggestions": true}))
            .unwrap()
            .include_suggestions
    );
    assert!(super::MyWorkQuery::from_args(&json!({"include_suggestions": "yes"})).is_err());

    let page = make_page(20, None);
    let mut input = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    input.signer.include_suggestions = false;
    let reply = assemble_reply(input).unwrap();
    assert_eq!(reply["scope"]["include_suggestions"], false);
    assert_eq!(reply["eligible_suggestions"]["items"], json!([]));
    assert_eq!(reply["recommended_next_step"]["kind"], "idle");
    assert_eq!(reply["completeness"]["complete"], true);
}
