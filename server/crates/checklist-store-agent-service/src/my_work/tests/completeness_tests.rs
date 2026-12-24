//! Completeness, lower-bound, continuation, and acknowledged-direction unit tests for `my_work` (CL-721).

use super::super::cursor::{DeliveryWatermark, MyWorkCursor};
use super::super::delivery::{DeliveryRow, ScannedDeliveries};
use super::super::queries::PagedValues;
use super::super::rank::assemble_reply;
use super::{KEY, base_input, make_page, row, ts};
use crate::agents::page::Page;
use serde_json::json;

#[test]
fn truncated_scan_never_reports_idle_as_complete_and_marks_lower_bounds() {
    let page = make_page(20, None);
    let rows: Vec<DeliveryRow> = (1..=20)
        .rev()
        .map(|i| row(&format!("r{i}"), i, "agent", "note", false))
        .collect();
    let queued = ScannedDeliveries {
        scanned_count: 200,
        scan_truncated: true,
        last_watermark: Some(DeliveryWatermark::new(ts(1), "del-r1".into(), "p1".into())),
        rows,
    };
    let reply =
        assemble_reply(base_input(&page, 20, queued, ScannedDeliveries::default())).unwrap();
    assert_ne!(reply["recommended_next_step"]["kind"], "idle");
    assert_eq!(reply["recommended_next_step"]["kind"], "incomplete_scan");
    assert_eq!(reply["recommended_next_step"]["complete"], false);
    assert_eq!(
        reply["recommended_next_step"]["urgent_candidates_unchecked"],
        true
    );
    assert_eq!(
        reply["recommended_next_step"]["next_action"]["tool"],
        "my_work"
    );
    let tok = reply["recommended_next_step"]["next_action"]["arguments"]["cursor"]
        .as_str()
        .unwrap();
    let reopened_page = make_page(20, Some(tok));
    let reopened = MyWorkCursor::open(&reopened_page).unwrap();
    assert_eq!(reopened.queued_before.unwrap().id, "del-r1");
    assert!(reopened.acked_exhausted);
    assert_eq!(reply["completeness"]["queue_complete"], false);
    assert_eq!(reply["completeness"]["urgent_candidates_unchecked"], true);
    let lbs = reply["completeness"]["lower_bound_counts"]
        .as_array()
        .unwrap();
    assert!(lbs.contains(&json!("urgent_attention")));
    assert!(lbs.contains(&json!("owner_directions")));
    assert!(lbs.contains(&json!("pending_replies_owed")));
    assert!(lbs.contains(&json!("unread_messages_ordinary")));
}

#[test]
fn empty_complete_queue_returns_idle_next_step() {
    let page = make_page(20, None);
    let mut input = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    input.explicit_project = None;
    input.projects.clear();
    input.total_authorized_projects = 0;
    let reply = assemble_reply(input).unwrap();
    assert_eq!(reply["recommended_next_step"]["kind"], "idle");
    assert_eq!(reply["recommended_next_step"]["complete"], true);
    assert!(reply["recommended_next_step"]["next_action"].is_null());
    assert_eq!(reply["completeness"]["complete"], true);
    assert_eq!(reply["completeness"]["queue_complete"], true);
}

#[test]
fn acknowledged_unaddressed_owner_direction_stays_visible_until_addressed() {
    let page = make_page(20, None);
    let mut unaddressed = row("dir-unaddr", 20, "human_ui", "direction", true);
    unaddressed.delivery_state = "acknowledged".into();
    unaddressed.acknowledged = true;
    unaddressed.addressed = false;

    let mut addressed = row("dir-addr", 10, "human_ui", "direction", true);
    addressed.delivery_state = "acknowledged".into();
    addressed.acknowledged = true;
    addressed.addressed = true;

    let acked = ScannedDeliveries {
        rows: vec![unaddressed, addressed],
        scanned_count: 2,
        scan_truncated: false,
        last_watermark: None,
    };
    let reply = assemble_reply(base_input(&page, 20, ScannedDeliveries::default(), acked)).unwrap();
    assert_eq!(reply["counts"]["owner_directions"], 1, "{reply}");
    assert_eq!(reply["counts"]["unread_messages_attention"], 0, "{reply}");
    assert_eq!(reply["messages"]["attention_count"], 1, "{reply}");
    assert_eq!(reply["recommended_next_step"]["kind"], "owner_direction");
    assert_eq!(reply["attention"][0]["message_id"], "msg-dir-unaddr");
    assert_eq!(reply["attention"][0]["acknowledged"], true);
}

#[test]
fn truncated_projects_reports_incomplete_scan_and_project_continuation() {
    let page = make_page(2, None);
    let mut input = base_input(
        &page,
        2,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    input.projects_truncated = true;
    input.total_authorized_projects = 70;
    let empty_but_truncated = assemble_reply(input).unwrap();
    assert_eq!(
        empty_but_truncated["recommended_next_step"]["kind"],
        "incomplete_scan"
    );
    assert_eq!(
        empty_but_truncated["completeness"]["projects_truncated"],
        true
    );
    let tok = empty_but_truncated["recommended_next_step"]["next_action"]["arguments"]["cursor"]
        .as_str()
        .unwrap();
    let reopened = MyWorkCursor::open(&make_page(2, Some(tok))).unwrap();
    assert_eq!(reopened.projects_offset(), 64);
}

#[test]
fn truncated_attention_sections_report_lower_bounds_and_continuations() {
    let page = make_page(2, None);
    let mut sec_input = base_input(
        &page,
        2,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    sec_input.paged.insert(
        "answered_requests",
        PagedValues {
            items: vec![
                json!({"kind": "answered_request", "priority_rank": 2, "project_id": "p1", "task_id": "t1", "key": "CL-1", "title": "Req", "responsible_role": "implementer", "reason": "answered", "next_action": {"tool": "task_context"}}),
            ],
            has_more: true,
            next_offset: 1,
        },
    );
    sec_input.paged.insert(
        "outstanding_replies",
        PagedValues {
            items: vec![
                json!({"kind": "outstanding_reply", "project_id": "p1", "message_id": "m1"}),
            ],
            has_more: true,
            next_offset: 1,
        },
    );
    let reply = assemble_reply(sec_input).unwrap();
    let lbs = reply["completeness"]["lower_bound_counts"]
        .as_array()
        .unwrap();
    assert!(lbs.contains(&json!("urgent_attention")));
    assert!(lbs.contains(&json!("answered_requests")));
    assert!(lbs.contains(&json!("outstanding_replies")));
    assert_eq!(
        reply["sections"]["answered_requests"]["is_lower_bound"],
        true
    );
    assert_eq!(reply["sections"]["outstanding_replies"]["has_more"], true);
    let ans_tok = reply["sections"]["answered_requests"]["next_cursor"]
        .as_str()
        .unwrap();
    let ans_cur = MyWorkCursor::open(&make_page(2, Some(ans_tok))).unwrap();
    assert_eq!(ans_cur.section_offset("answered_requests"), 1);
    assert!(Page::new(&KEY, &json!({"kind": "other"}), 2, Some(ans_tok)).is_err());
}
