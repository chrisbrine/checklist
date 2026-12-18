//! AC 2 & AC 3 wait registration, durable deduplicated wait notices, and recipient inbox checks.

use super::bootstrap::{TASK_T2, TASK_T3, TASK_T4};
use super::env::{Env, PROJECT, Value, json};
use checklist_store_identity::Credentials;

pub(crate) async fn register_waits_on_t2(env: &Env) {
    let waits = [
        (TASK_T4, "handoff", "T4 waits on T2 handoff status"),
        (TASK_T4, "completion", "T4 also waits on T2 completion"),
        (
            TASK_T3,
            "completion",
            "Unclaimed T3 waits on T2 shared.rs release",
        ),
    ];
    for (waiter_task, release_event, reason) in waits {
        env.ok(
            &env.team.coord_a,
            "work_wait_record",
            json!({
                "project_id": PROJECT, "action": "register",
                "waiting_task_id": waiter_task, "target_task_id": TASK_T2,
                "reason": reason, "release_event": release_event,
                "responsible_party": {"kind": "role", "role": "implementer"}
            }),
        )
        .await;
    }
}

pub(crate) async fn assert_prior_coordinator_received_takeover(env: &Env) {
    let inbox_a = env
        .ok(
            &env.team.coord_a,
            "session_inbox",
            json!({"project_id": PROJECT, "view": "actionable"}),
        )
        .await;
    let received = inbox_a["items"].as_array().unwrap().iter().any(|item| {
        item["message"]["body"]
            .as_str()
            .unwrap_or("")
            .contains("took over Triage")
    });
    assert!(
        received,
        "prior coordinator must receive takeover notice: {inbox_a}"
    );
}

pub(crate) async fn send_handoff_wait_notices_and_verify_dedup(env: &Env) {
    let plan = send_and_dedup_t2_notice(
        env,
        "handoff",
        "evt-t2-handoff-1",
        "T2 authority transferred to worker_b2; Triage led by coord_b.",
        1,
    )
    .await;
    let notices = plan["planned_notices"].as_array().unwrap();
    let t4_n = find_dest(notices, &format!("ticket:{TASK_T4}"));
    assert_eq!(t4_n["wait_ids"].as_array().unwrap().len(), 2);
    assert!(has_recipient(t4_n, &env.team.worker_c.issuer_id), "{t4_n}");
    let t3_n = find_dest(notices, &format!("ticket:{TASK_T3}"));
    assert_eq!(t3_n["no_current_handler"], true);
    assert!(has_recipient(t3_n, &env.team.coord_b.issuer_id), "{t3_n}");
    assert!(!has_recipient(t3_n, &env.team.coord_a.issuer_id), "{t3_n}");
    verify_notice_inboxes(env).await;
}

/// Shared prepare -> send -> replay -> re-prepare dedup check for T2 wait events.
pub(crate) async fn send_and_dedup_t2_notice(
    env: &Env,
    event_kind: &str,
    event_id: &str,
    summary: &str,
    expected_total_per_ticket: i64,
) -> Value {
    let b2 = &env.team.worker_b2;
    let plan = env
        .ok(
            b2,
            "wait_notice_prepare",
            json!({
                "project_id": PROJECT, "source_task_id": TASK_T2,
                "event_kind": event_kind, "event_id": event_id,
                "result_summary": summary
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(
        (&plan["preview_only"], &plan["sent"], &plan["turns_started"]),
        (&json!(true), &json!(false), &json!(0))
    );
    assert_eq!(
        plan["planned_notices"].as_array().unwrap().len(),
        2,
        "{plan}"
    );
    let plan_id = plan["notice_plan_id"].as_str().unwrap();
    let sent = env
        .ok(
            b2,
            "wait_notice_send",
            json!({"project_id": PROJECT, "notice_plan_id": plan_id}),
        )
        .await["data"]
        .clone();
    assert_eq!(
        (&sent["counts"]["sent"], &sent["counts"]["deduplicated"]),
        (&json!(2), &json!(0))
    );
    assert_eq!(
        (&sent["grants_authority"], &sent["turns_started"]),
        (&json!(false), &json!(0))
    );
    verify_dedup_and_counts(
        env,
        (plan_id, event_kind, event_id),
        expected_total_per_ticket,
    )
    .await;
    plan
}

async fn verify_dedup_and_counts(
    env: &Env,
    (plan_id, event_kind, event_id): (&str, &str, &str),
    expected_total: i64,
) {
    let b2 = &env.team.worker_b2;
    let replay = env
        .ok(
            b2,
            "wait_notice_send",
            json!({"project_id": PROJECT, "notice_plan_id": plan_id}),
        )
        .await["data"]
        .clone();
    assert_eq!(replay["counts"]["deduplicated"], 2);
    let re_plan = env
        .ok(
            b2,
            "wait_notice_prepare",
            json!({
                "project_id": PROJECT, "source_task_id": TASK_T2,
                "event_kind": event_kind, "event_id": event_id
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(re_plan["counts"]["already_sent"], 2);
    let re_send = env
        .ok(
            b2,
            "wait_notice_send",
            json!({"project_id": PROJECT, "notice_plan_id": re_plan["notice_plan_id"]}),
        )
        .await["data"]
        .clone();
    assert_eq!(re_send["counts"]["deduplicated"], 2);
    for tid in [TASK_T3, TASK_T4] {
        assert_eq!(
            count_task_notes(env, tid).await,
            expected_total,
            "{tid} must have exactly {expected_total} durable notice(s)"
        );
    }
}

async fn verify_notice_inboxes(env: &Env) {
    assert!(inbox_has_task(env, &env.team.worker_c, TASK_T4).await);
    assert!(inbox_has_task(env, &env.team.coord_b, TASK_T3).await);
    assert!(!inbox_has_task(env, &env.team.coord_a, TASK_T3).await);
}

async fn inbox_has_task(env: &Env, creds: &Credentials, task_id: &str) -> bool {
    let inbox = env
        .ok(
            creds,
            "session_inbox",
            json!({"project_id": PROJECT, "view": "actionable"}),
        )
        .await;
    inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["message"]["task_id"] == task_id)
}

fn has_recipient(notice: &Value, session_id: &str) -> bool {
    notice["current_recipients"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["session_id"] == session_id)
}

fn find_dest<'a>(notices: &'a [Value], key: &str) -> &'a Value {
    notices
        .iter()
        .find(|n| n["destination_key"] == key)
        .unwrap_or_else(|| panic!("missing notice destination {key}"))
}

async fn count_task_notes(env: &Env, task_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.messages WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap()
}

pub(crate) async fn verify_handoff_notice_recipients(
    env: &Env,
    payload: &Value,
    key: &str,
    expected: &[&Credentials],
    excluded: &Credentials,
) {
    let notices = payload[key]
        .as_array()
        .unwrap_or_else(|| panic!("missing {key} array: {payload}"));
    assert_eq!(notices.len(), 1, "expected 1 {key} message: {payload}");
    let msg_id = notices[0]["message_id"]
        .as_str()
        .expect("notice message_id");
    for creds in expected {
        let count = count_inbox_message(env, creds, msg_id).await;
        assert_eq!(
            count, 1,
            "{key} {msg_id} must deliver exactly 1 copy to {}",
            creds.issuer_id
        );
    }
    let sender_count = count_inbox_message(env, excluded, msg_id).await;
    assert_eq!(
        sender_count, 0,
        "{key} {msg_id} must not notify actor {}",
        excluded.issuer_id
    );
}

async fn count_inbox_message(env: &Env, creds: &Credentials, msg_id: &str) -> usize {
    let inbox = env
        .ok(
            creds,
            "session_inbox",
            json!({"project_id": PROJECT, "view": "actionable"}),
        )
        .await;
    inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["message"]["id"] == msg_id)
        .count()
}
