//! December ticket / October project-history isolation and anchor validation tests (CL-720).

use super::harness::{Cl720Env, TimedEvent, append_timed_event, expect_rule_err, seed_ticket};
use crate::suite_pass39_cl720::identity_fixture::PROJECT;
use checklist_store_activity_service::activity::ChangesReadQuery;
use serde_json::json;

pub(super) async fn december_ticket_excludes_october_project_history() {
    let env = Cl720Env::new().await;
    env.revoke_other_project(&env.worker_a).await;
    seed_october_and_december_history(&env).await;
    verify_cursorless_snapshot_and_next_commit(&env).await;
    verify_deliberate_historical_reads(&env).await;
    verify_invalid_anchor_inputs(&env).await;
}

async fn seed_october_and_december_history(env: &Cl720Env) {
    seed_october_project_events(env).await;
    seed_december_ticket_events(env).await;
}

async fn seed_october_project_events(env: &Cl720Env) {
    for i in 0..65_u32 {
        append_timed_event(
            &env.fixture.pool,
            &TimedEvent {
                project: PROJECT,
                entity_id: PROJECT,
                entity_kind: "project",
                actor: &env.worker_a.issuer_id,
                kind: "policy_updated",
                occurred_at: &format!("2026-10-15T10:{:02}:{:02}Z", i / 60, i % 60),
                payload: json!({"october_rev": i + 1}),
            },
        )
        .await;
    }
}

async fn seed_december_ticket_events(env: &Cl720Env) {
    let dec_created = "2026-12-18T15:00:00Z";
    seed_ticket(
        &env.fixture.pool,
        PROJECT,
        "task-dec-1",
        "CL-901",
        "December Ticket",
        dec_created,
    )
    .await;
    seed_ticket(
        &env.fixture.pool,
        PROJECT,
        "task-dec-2",
        "CL-902",
        "Imported Dec Ticket",
        dec_created,
    )
    .await;
    let events = [
        (
            "task-dec-1",
            "task",
            "task_created",
            "2026-12-18T15:00:01Z",
            json!({"task_id": "task-dec-1", "key": "CL-901"}),
        ),
        (
            "task-dec-1",
            "task",
            "work_claimed",
            "2026-12-18T16:00:00Z",
            json!({"task_id": "task-dec-1", "attempt_id": "att-dec-1"}),
        ),
        (
            PROJECT,
            "project",
            "policy_updated",
            "2026-12-19T09:00:00Z",
            json!({"december_policy": true}),
        ),
    ];
    for (entity_id, entity_kind, kind, occurred_at, payload) in events {
        append_timed_event(
            &env.fixture.pool,
            &TimedEvent {
                project: PROJECT,
                entity_id,
                entity_kind,
                actor: &env.worker_a.issuer_id,
                kind,
                occurred_at,
                payload,
            },
        )
        .await;
    }
}

async fn verify_cursorless_snapshot_and_next_commit(env: &Cl720Env) {
    let cursorless = env
        .call(&env.worker_a, task_query("task-dec-1", None, None))
        .await
        .unwrap();
    assert_eq!(cursorless["count"], 0, "{cursorless}");
    assert_eq!(cursorless["has_more"], false);
    assert_eq!(cursorless["anchor"]["resolved"], "current_snapshot");
    assert_eq!(cursorless["anchor"]["default_applied"], true);
    assert!(!cursorless.to_string().contains("\"seq\""));

    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-dec-1",
            entity_kind: "task",
            actor: &env.worker_a.issuer_id,
            kind: "work_submitted",
            occurred_at: "2026-12-20T12:00:00Z",
            payload: json!({"task_id": "task-dec-1", "manifest_id": "man-1"}),
        },
    )
    .await;
    let snap_cursor = cursorless["next_cursor"].as_str().unwrap();
    let after = env
        .call(
            &env.worker_a,
            task_query("task-dec-1", Some(snap_cursor), None),
        )
        .await
        .unwrap();
    assert_eq!(after["count"], 1, "{after}");
    assert_eq!(after["changes"][0]["kind"], "work_submitted");
}

async fn verify_deliberate_historical_reads(env: &Cl720Env) {
    let hist = env
        .call(
            &env.worker_a,
            task_query("task-dec-1", None, Some("beginning_of_history")),
        )
        .await
        .unwrap();
    assert_eq!(hist["anchor"]["resolved"], "beginning_of_history");
    assert_eq!(
        hist["anchor"]["pre_creation_project_history_excluded"],
        true
    );
    let kinds: Vec<&str> = hist["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "task_created",
            "work_claimed",
            "policy_updated",
            "work_submitted",
        ],
        "must exclude 65 October project events and keep December ticket + post-creation policy"
    );

    let hist2 = env
        .call(
            &env.worker_a,
            task_query("task-dec-2", None, Some("beginning_of_history")),
        )
        .await
        .unwrap();
    assert_eq!(hist2["count"], 1, "{hist2}");
    assert_eq!(hist2["changes"][0]["kind"], "policy_updated");
    assert_eq!(
        hist2["changes"][0]["occurred_at"],
        "2026-12-19T09:00:00.000000Z"
    );
}

async fn verify_invalid_anchor_inputs(env: &Cl720Env) {
    let snap = env
        .call(
            &env.worker_a,
            task_query("task-dec-1", None, Some("current_snapshot")),
        )
        .await
        .unwrap();
    assert_eq!(snap["anchor"]["default_applied"], false);
    let cur = snap["next_cursor"].as_str().unwrap();
    let bad_anchor = expect_rule_err(
        env.call(
            &env.worker_a,
            task_query("task-dec-1", None, Some("unknown_anchor")),
        )
        .await,
        "INVALID_INPUT",
    );
    assert_eq!(bad_anchor["field"], "start_from");

    let conflict = expect_rule_err(
        env.call(
            &env.worker_a,
            task_query("task-dec-1", Some(cur), Some("current_snapshot")),
        )
        .await,
        "INVALID_INPUT",
    );
    assert_eq!(conflict["field"], "start_from");
}

fn task_query<'a>(
    task: &'a str,
    cursor: Option<&'a str>,
    start_from: Option<&'a str>,
) -> ChangesReadQuery<'a> {
    ChangesReadQuery {
        project: Some(PROJECT),
        task: Some(task),
        cursor,
        start_from,
        limit: Some(50),
        ..ChangesReadQuery::default()
    }
}
