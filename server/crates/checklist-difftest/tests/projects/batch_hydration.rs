#[path = "query_counter.rs"]
mod query_counter;
#[path = "batch_hydration_seed.rs"]
mod seed;

use super::Server;
use checklist_store_project_service::projects::ticket_page;
use checklist_store_projects::{Fault, ReadState, epics};
use checklist_store_triage::projection as triage_projection;
use query_counter::CountedPg;
use seed::{Seeded, seed_project};
use serde_json::{Value, json};

fn owner_state<'a>(grants: &'a [(String, i64)], key: &'a [u8]) -> ReadState<'a> {
    ReadState {
        owner: true,
        grants,
        workspace_project: None,
        binding: json!(["incarnation", "owner"]),
        key,
    }
}

async fn count_task_list(
    counted: &mut CountedPg,
    project: &str,
    args: &Value,
    state: &ReadState<'_>,
) -> (Value, usize) {
    counted.reset();
    let (data, _) = ticket_page::page(&mut counted.conn, Some(project), args, state)
        .await
        .unwrap();
    (data, counted.queries())
}

async fn count_triage_list(counted: &mut CountedPg, project: &str, args: &Value) -> (Value, usize) {
    counted.reset();
    let data = triage_projection::list(&mut counted.conn, project, args)
        .await
        .unwrap();
    (data, counted.queries())
}

async fn count_epic_list(
    counted: &mut CountedPg,
    project: &str,
    args: &Value,
    state: &ReadState<'_>,
) -> (Value, usize) {
    counted.reset();
    let data = epics::list(&mut counted.conn, project, args, state)
        .await
        .unwrap();
    (data, counted.queries())
}

fn retain_fields(row: &Value, fields: &[&str]) -> Value {
    let mut copy = row.clone();
    let obj = copy.as_object_mut().unwrap();
    obj.retain(|key, _| {
        matches!(key.as_str(), "id" | "key" | "revision") || fields.contains(&key.as_str())
    });
    copy
}

#[tokio::test]
async fn task_triage_and_epic_list_batch_hydration_and_field_gating() {
    let seeded = seed_project().await;
    let grants = vec![(seeded.project.clone(), 1)];
    let key = [17u8; 32];
    let state = owner_state(&grants, &key);
    let mut counted = CountedPg::connect(&seeded.server.fixture.pool).await;
    verify_task_list(&seeded, &state, &mut counted).await;
    verify_task_field_gates(&seeded, &state, &mut counted).await;
    verify_triage_list(&seeded, &mut counted).await;
    verify_epic_list(&seeded, &state, &mut counted).await;
}

async fn verify_task_list(seeded: &Seeded, state: &ReadState<'_>, counted: &mut CountedPg) {
    let (full, q_full) =
        count_task_list(counted, &seeded.project, &json!({"limit": 12}), state).await;
    let tasks = full["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 12);
    assert_eq!(tasks[11]["canonical_task_id"], seeded.tasks[0]);
    assert!(
        tasks[5]["status_reason"]["text"]
            .as_str()
            .unwrap()
            .contains("Waiting")
    );
    assert_eq!(tasks[1]["prerequisites_satisfied"], true);
    assert_eq!(tasks[3]["prerequisites_satisfied"], false);
    assert_eq!(tasks[3]["effective_readiness"], "blocked");
    assert_eq!(tasks[7]["active_attention"], false);
    assert_eq!(tasks[6]["active_attention"], true);
    assert!(
        q_full <= 8,
        "expected batched full task_list <= 8 queries, got {q_full}"
    );
    verify_task_paging(seeded, state, counted, tasks).await;
    verify_owner_summary(seeded, state, counted).await;
}

async fn verify_task_paging(
    seeded: &Seeded,
    state: &ReadState<'_>,
    counted: &mut CountedPg,
    tasks: &[Value],
) {
    let (p1, q_p1) = count_task_list(counted, &seeded.project, &json!({"limit": 7}), state).await;
    let cursor = p1["next_cursor"].as_str().unwrap();
    let (p2, q_p2) = count_task_list(
        counted,
        &seeded.project,
        &json!({"limit": 7, "cursor": cursor}),
        state,
    )
    .await;
    let mut paged = p1["tasks"].as_array().unwrap().clone();
    paged.extend(p2["tasks"].as_array().unwrap().iter().cloned());
    assert_eq!(paged.as_slice(), tasks);
    assert!(
        q_p1 <= 7,
        "page 1 without duplicates should skip canonical CTE, got {q_p1}"
    );
    assert!(
        q_p2 <= 8,
        "page 2 should stay batched <= 8 queries, got {q_p2}"
    );
    for task in tasks {
        let key = task["key"].as_str().unwrap();
        let (single, _) =
            count_task_list(counted, &seeded.project, &json!({"keys": [key]}), state).await;
        assert_eq!(&single["tasks"][0], task);
    }
}

async fn verify_owner_summary(seeded: &Seeded, state: &ReadState<'_>, counted: &mut CountedPg) {
    let summary_args = json!({
        "limit": 20,
        "http_summary": "",
        "view": {"surface": "tickets", "status_filter": "all", "tag_filter": "all", "group_by": "status", "order_by": "manual"}
    });
    let (summary, q_summary) =
        count_task_list(counted, &seeded.project, &summary_args, state).await;
    assert!(summary["tickets_page"]["tasks"].as_array().unwrap().len() >= 10);
    assert!(summary["tickets_page"]["triages"].as_array().unwrap().len() >= 3);
    assert!(
        q_summary <= 15,
        "owner summary should batch triages & tasks <= 15 queries, got {q_summary}"
    );
}

async fn verify_task_field_gates(seeded: &Seeded, state: &ReadState<'_>, counted: &mut CountedPg) {
    let (full, _) = count_task_list(counted, &seeded.project, &json!({"limit": 12}), state).await;
    let tasks = full["tasks"].as_array().unwrap();
    for (fields, max_queries) in [
        (&["title", "status", "priority", "epic_id"][..], 3usize),
        (&["title", "tags"][..], 4usize),
        (
            &["title", "effective_readiness", "pickup_eligible"][..],
            4usize,
        ),
        (&["title", "active_attention"][..], 4usize),
        (&["title", "status_reason"][..], 4usize),
        (&["title", "canonical_task_id"][..], 4usize),
    ] {
        let (projected, queries) = count_task_list(
            counted,
            &seeded.project,
            &json!({"limit": 12, "fields": fields}),
            state,
        )
        .await;
        let expected: Vec<_> = tasks.iter().map(|r| retain_fields(r, fields)).collect();
        assert_eq!(projected["tasks"], json!(expected), "fields={fields:?}");
        assert_eq!(
            queries, max_queries,
            "fields={fields:?} expected exactly {max_queries} queries, got {queries}"
        );
    }
}

async fn verify_triage_list(seeded: &Seeded, counted: &mut CountedPg) {
    let (full, q_full) = count_triage_list(counted, &seeded.project, &json!({})).await;
    let groups = full["groups"].as_array().unwrap();
    assert_eq!(groups.len(), seeded.triages.len());
    assert_eq!(q_full, 5, "full triage_list should use 5 batched queries");
    for group in groups {
        let tid = group["id"].as_str().unwrap();
        let single = triage_projection::project_view(&mut counted.conn, &seeded.project, tid)
            .await
            .unwrap();
        assert_eq!(group, &single);
    }
    let missing = triage_projection::list(
        &mut counted.conn,
        &seeded.project,
        &json!({"triage_id": "00000000-0000-4000-8000-000000009999"}),
    )
    .await;
    assert!(matches!(missing, Err(Fault::Rule("NOT_FOUND", _))));

    for (fields, expected_queries) in [
        (&["name", "purpose", "archived"][..], 1usize),
        (&["orchestrator", "plan"][..], 2usize),
        (&["members", "member_count", "derived_status"][..], 2usize),
        (&["active_attention"][..], 3usize),
        (&["membership_history"][..], 2usize),
        (&["batches"][..], 2usize),
    ] {
        let (projected, queries) =
            count_triage_list(counted, &seeded.project, &json!({"fields": fields})).await;
        let expected: Vec<_> = groups.iter().map(|g| retain_fields(g, fields)).collect();
        assert_eq!(projected["groups"], json!(expected), "fields={fields:?}");
        assert_eq!(
            queries, expected_queries,
            "triage_list fields={fields:?} expected {expected_queries} queries, got {queries}"
        );
    }
}

async fn verify_epic_list(seeded: &Seeded, state: &ReadState<'_>, counted: &mut CountedPg) {
    let (full, q_full) =
        count_epic_list(counted, &seeded.project, &json!({"limit": 10}), state).await;
    let groups = full["groups"].as_array().unwrap();
    assert_eq!(groups.len(), seeded.epics.len());
    assert_eq!(q_full, 2, "epic_list should use 2 queries");

    let (p1, q_p1) = count_epic_list(counted, &seeded.project, &json!({"limit": 5}), state).await;
    let cursor = p1["next_cursor"].as_str().unwrap();
    let (p2, q_p2) = count_epic_list(
        counted,
        &seeded.project,
        &json!({"limit": 5, "cursor": cursor}),
        state,
    )
    .await;
    assert_eq!(q_p1, 2);
    assert_eq!(q_p2, 2);
    let mut paged = p1["groups"].as_array().unwrap().clone();
    paged.extend(p2["groups"].as_array().unwrap().iter().cloned());
    assert_eq!(&paged, groups);

    for epic_id in &seeded.epics {
        let single = epics::list(
            &mut counted.conn,
            &seeded.project,
            &json!({"epic_id": epic_id}),
            state,
        )
        .await
        .unwrap();
        let expected = groups.iter().find(|g| g["id"] == *epic_id).unwrap();
        assert_eq!(&single["groups"][0], expected);
    }
}
