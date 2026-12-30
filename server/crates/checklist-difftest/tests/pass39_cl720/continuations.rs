//! Snapshot continuation binding and gap-free pagination tests (CL-720).

use super::harness::{Cl720Env, TimedEvent, append_timed_event, seed_attempt, seed_ticket};
use crate::suite_pass39_cl720::identity_fixture::PROJECT;
use checklist_store_activity_service::activity::{
    ChangesCursorOrigin, ChangesReadQuery, ChangesScopeTarget, mint_changes_continuation,
};
use checklist_store_core::Lane;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) async fn snapshot_continuations_gap_free_pagination_and_mid_read_commits() {
    let env = Cl720Env::new().await;
    env.revoke_other_project(&env.worker_a).await;
    seed_ticket(
        &env.fixture.pool,
        PROJECT,
        "task-snap",
        "CL-920",
        "Snapshot Task",
        "2026-12-18T12:00:00Z",
    )
    .await;
    seed_attempt(
        &env.fixture.pool,
        PROJECT,
        "att-snap",
        "task-snap",
        &env.worker_a.issuer_id,
        "active",
    )
    .await;
    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-snap",
            entity_kind: "task",
            actor: &env.worker_a.issuer_id,
            kind: "work_claimed",
            occurred_at: "2026-12-18T12:05:00Z",
            payload: json!({"task_id": "task-snap", "attempt_id": "att-snap"}),
        },
    )
    .await;

    let (tc_cur, wr_cur, mw_cur) = mint_and_verify_continuations(&env).await;
    let expected = seed_post_snapshot_events(&env).await;
    verify_paged_drain(&env, &tc_cur, None, &expected, 1, "task_context").await;
    verify_paged_drain(
        &env,
        &wr_cur,
        Some("last_resume"),
        &expected,
        2,
        "work_resume",
    )
    .await;
    verify_my_work_mid_pagination(&env, &mw_cur, &expected).await;
}

async fn mint_and_verify_continuations(env: &Cl720Env) -> (String, String, String) {
    let tc_target = ChangesScopeTarget::Task {
        project_id: PROJECT,
        task_id: "task-snap",
    };
    let tc_cont = env
        .mint_continuation(
            &env.worker_a,
            Some(PROJECT),
            tc_target,
            ChangesCursorOrigin::TaskContext,
        )
        .await;
    let wr_cont = env
        .mint_continuation(
            &env.worker_a,
            Some(PROJECT),
            tc_target,
            ChangesCursorOrigin::WorkResume,
        )
        .await;
    let mw_target = ChangesScopeTarget::MyWork {
        project_id: None,
        session_id: &env.worker_a.issuer_id,
    };
    let mw_cont = env
        .mint_continuation(&env.worker_a, None, mw_target, ChangesCursorOrigin::MyWork)
        .await;
    assert_eq!(tc_cont["available"], true);
    assert_eq!(tc_cont["origin"], "task_context");
    assert_eq!(wr_cont["origin"], "work_resume");
    assert_eq!(mw_cont["origin"], "my_work");
    assert!(!tc_cont.to_string().contains("\"seq\""));

    let (mut tx, _) = env
        .fixture
        .store
        .primary()
        .begin(Lane::Snapshot)
        .await
        .unwrap();
    let unavail = mint_changes_continuation(
        &mut tx,
        None,
        env.fixture.store.identity(),
        &env.key,
        tc_target,
        ChangesCursorOrigin::TaskContext,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(unavail["available"], false);
    assert!(unavail["cursor"].is_null());
    (
        tc_cont["cursor"].as_str().unwrap().to_owned(),
        wr_cont["cursor"].as_str().unwrap().to_owned(),
        mw_cont["cursor"].as_str().unwrap().to_owned(),
    )
}

async fn seed_post_snapshot_events(env: &Cl720Env) -> Vec<&'static str> {
    let base = json!({"task_id": "task-snap"});
    let rr = json!({"task_id": "task-snap", "review_request_id": "rr-1"});
    let sub = json!({"task_id": "task-snap", "manifest_id": "man-1"});
    let steps = [
        ("task_edited", "2026-12-19T12:01:00Z", base.clone()),
        ("task_edited", "2026-12-19T12:01:05Z", base.clone()),
        ("ignored_heartbeat", "2026-12-19T12:01:10Z", base.clone()),
        ("review_requested", "2026-12-19T12:02:00Z", rr),
        ("work_submitted", "2026-12-19T12:03:00Z", sub),
        ("task_edited", "2026-12-19T12:04:00Z", base.clone()),
        ("task_completed", "2026-12-19T12:05:00Z", base),
    ];
    for (kind, occurred_at, payload) in steps {
        append_timed_event(
            &env.fixture.pool,
            &TimedEvent {
                project: PROJECT,
                entity_id: "task-snap",
                entity_kind: "task",
                actor: &env.worker_a.issuer_id,
                kind,
                occurred_at,
                payload,
            },
        )
        .await;
    }
    vec![
        "task_edited",
        "task_edited",
        "review_requested",
        "work_submitted",
        "task_edited",
        "task_completed",
    ]
}

async fn verify_paged_drain(
    env: &Cl720Env,
    start_cursor: &str,
    first_start_from: Option<&str>,
    expected_kinds: &[&str],
    limit: i64,
    expected_origin: &str,
) {
    let mut cursor = start_cursor.to_owned();
    let mut seen_ids = BTreeSet::new();
    let mut flattened_kinds = Vec::new();
    for page_idx in 0..20 {
        let page = env
            .call(
                &env.worker_a,
                ChangesReadQuery {
                    project: Some(PROJECT),
                    task: Some("task-snap"),
                    cursor: Some(&cursor),
                    start_from: if page_idx == 0 {
                        first_start_from
                    } else {
                        None
                    },
                    limit: Some(limit),
                    ..ChangesReadQuery::default()
                },
            )
            .await
            .unwrap();
        assert!(!page.to_string().contains("\"seq\""));
        if page_idx == 0 {
            assert_eq!(page["anchor"]["cursor_origin"], expected_origin);
        }
        if page_idx == 0
            && let Some(sf) = first_start_from
        {
            assert_eq!(page["anchor"]["resolved"], sf);
        }
        collect_page_events(&page, &mut seen_ids, &mut flattened_kinds);
        let next = page["next_cursor"].as_str().unwrap().to_owned();
        if page["has_more"] == false {
            assert_eq!(flattened_kinds, expected_kinds, "limit={limit}");
            return;
        }
        assert_ne!(next, cursor);
        cursor = next;
    }
    panic!("pagination did not converge for limit={limit}");
}

async fn verify_my_work_mid_pagination(env: &Cl720Env, mw_cursor: &str, expected_before: &[&str]) {
    let p1 = env
        .call(
            &env.worker_a,
            ChangesReadQuery {
                scope: Some("my_work"),
                cursor: Some(mw_cursor),
                limit: Some(2),
                ..ChangesReadQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(p1["anchor"]["cursor_origin"], "my_work");
    assert_eq!(p1["has_more"], true);

    append_timed_event(
        &env.fixture.pool,
        &TimedEvent {
            project: PROJECT,
            entity_id: "task-snap",
            entity_kind: "task",
            actor: &env.worker_a.issuer_id,
            kind: "review_recorded",
            occurred_at: "2026-12-19T12:06:00Z",
            payload: json!({"task_id": "task-snap", "review_id": "rev-mid"}),
        },
    )
    .await;

    let mut seen = BTreeSet::new();
    let mut kinds = Vec::new();
    collect_page_events(&p1, &mut seen, &mut kinds);
    let mut cur = p1["next_cursor"].as_str().unwrap().to_owned();
    for _ in 0..20 {
        let page = env
            .call(
                &env.worker_a,
                ChangesReadQuery {
                    scope: Some("my_work"),
                    cursor: Some(&cur),
                    limit: Some(2),
                    ..ChangesReadQuery::default()
                },
            )
            .await
            .unwrap();
        collect_page_events(&page, &mut seen, &mut kinds);
        cur = page["next_cursor"].as_str().unwrap().to_owned();
        if page["has_more"] == false {
            break;
        }
    }
    let mut want = expected_before.to_vec();
    want.push("review_recorded");
    assert_eq!(kinds, want);
}

fn collect_page_events(page: &Value, seen: &mut BTreeSet<String>, kinds: &mut Vec<String>) {
    for item in page["changes"].as_array().unwrap() {
        collect_change_item(item, seen, kinds);
    }
}

fn collect_change_item(item: &Value, seen: &mut BTreeSet<String>, kinds: &mut Vec<String>) {
    if item["category"] != "edit_group" {
        let eid = item["id"].as_str().unwrap().to_owned();
        assert!(seen.insert(eid), "duplicate event {item}");
        kinds.push(item["kind"].as_str().unwrap().to_owned());
        return;
    }
    for r in item["source_refs"].as_array().unwrap() {
        let eid = r["event_id"].as_str().unwrap().to_owned();
        assert!(seen.insert(eid), "duplicate grouped event");
        kinds.push("task_edited".into());
    }
}
