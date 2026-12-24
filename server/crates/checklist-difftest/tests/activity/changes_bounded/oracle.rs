//! Ordered-oracle paging parity under concurrent writes, filtered noise, and grouped edits (CL-716 item 2).

use super::harness::{BoundedEnv, SeedEvent, append_seed_events, revoke_default_projects};
use checklist_store_activity_service::activity::ChangesReadQuery;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio::sync::Barrier;

#[derive(Clone, Debug, PartialEq, Eq)]
struct OracleEntry {
    event_id: String,
    project_id: String,
    category: String,
    actionable: bool,
    source_ref: Value,
}

async fn setup_oracle_env(project_count: usize) -> (BoundedEnv, Vec<String>, String, i64) {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let projects = env.seed_projects_and_claims(project_count, true).await;
    let baseline = env
        .call_changes(&env.worker_a, my_work(None, 50))
        .await
        .unwrap();
    let start_cursor = baseline["next_cursor"].as_str().unwrap().to_owned();
    let start_seq = current_head(&env.fixture.pool).await;
    (env, projects, start_cursor, start_seq)
}

pub(super) async fn oracle_paged_feed_with_noise_and_grouped_edits() {
    let (env, projects, start_cursor, start_seq) = setup_oracle_env(6).await;

    seed_mixed_workload(&env.fixture.pool, &projects).await;
    let end_seq = current_head(&env.fixture.pool).await;
    let expected = build_oracle(&env.fixture.pool, &projects, start_seq, end_seq).await;
    assert!(expected.iter().any(|e| e.category == "low_value_edit"));
    assert!(expected.iter().any(|e| e.actionable));
    assert!(expected.len() >= 30);

    for limit in [1i64, 2, 3, 7, 50] {
        let pages = drain_all_pages(&env, &start_cursor, limit).await;
        assert_replay_matches(&env, &start_cursor, limit, &pages[0]).await;
        assert_pages_match_oracle(&pages, &expected, limit);
    }
}

pub(super) async fn oracle_paged_feed_under_concurrent_writes() {
    let (env, projects, start_cursor, start_seq) = setup_oracle_env(8).await;
    let env = Arc::new(env);

    let barrier = Arc::new(Barrier::new(5));
    let mut writers = Vec::new();
    for worker_idx in 0..4usize {
        let pool = env.fixture.pool.clone();
        let slice = projects[worker_idx * 2..worker_idx * 2 + 2].to_vec();
        let gate = barrier.clone();
        writers.push(tokio::spawn(run_writer_rounds(
            pool, slice, worker_idx, gate,
        )));
    }

    barrier.wait().await;
    let mut cursor = Some(start_cursor);
    let mut collected_pages = Vec::new();
    for _ in 0..12 {
        let page = env
            .call_changes(&env.worker_a, my_work(cursor.as_deref(), 3))
            .await
            .unwrap();
        cursor = Some(page["next_cursor"].as_str().unwrap().to_owned());
        collected_pages.push(page);
        tokio::task::yield_now().await;
    }
    for handle in writers {
        handle.await.unwrap();
    }
    let tail = drain_all_pages(&env, cursor.as_deref().unwrap(), 3).await;
    collected_pages.extend(tail);

    let end_seq = current_head(&env.fixture.pool).await;
    let expected = build_oracle(&env.fixture.pool, &projects, start_seq, end_seq).await;
    assert!(
        expected.len() >= 96,
        "expected >=96 concurrent entries, got {}",
        expected.len()
    );
    assert_pages_match_oracle(&collected_pages, &expected, 3);
}

async fn run_writer_rounds(
    pool: PgPool,
    slice: Vec<String>,
    worker_idx: usize,
    gate: Arc<Barrier>,
) {
    gate.wait().await;
    for round in 0..8i64 {
        append_concurrent_round(&pool, &slice, worker_idx, round).await;
        tokio::task::yield_now().await;
    }
}

fn my_work(cursor: Option<&str>, limit: i64) -> ChangesReadQuery<'_> {
    ChangesReadQuery {
        project: None,
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor,
        start_from: None,
        limit: Some(limit),
    }
}

async fn current_head(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT event_head FROM checklist.installation")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn drain_all_pages(env: &BoundedEnv, start_cursor: &str, limit: i64) -> Vec<Value> {
    let mut pages = Vec::new();
    let mut cursor = start_cursor.to_owned();
    for step in 0..500 {
        let page = env
            .call_changes(&env.worker_a, my_work(Some(&cursor), limit))
            .await
            .unwrap();
        assert!(
            !page.to_string().contains("\"seq\""),
            "leaked private seq on step {step}: {page}"
        );
        let next = page["next_cursor"].as_str().unwrap().to_owned();
        let has_more = page["has_more"].as_bool().unwrap();
        pages.push(page);
        if !has_more {
            return pages;
        }
        assert_ne!(next, cursor, "cursor must advance when has_more is true");
        cursor = next;
    }
    panic!("paging did not terminate within 500 pages for limit={limit}");
}

async fn assert_replay_matches(env: &BoundedEnv, cursor: &str, limit: i64, first_page: &Value) {
    let replay = env
        .call_changes(&env.worker_a, my_work(Some(cursor), limit))
        .await
        .unwrap();
    assert_eq!(replay["changes"], first_page["changes"]);
    assert_eq!(replay["has_more"], first_page["has_more"]);
}

fn assert_pages_match_oracle(pages: &[Value], expected: &[OracleEntry], limit: i64) {
    let mut flattened = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for page in pages {
        let items = page["changes"].as_array().unwrap();
        assert!(items.len() <= limit as usize);
        for item in items {
            flatten_item(item, &mut flattened, &mut seen_ids);
        }
    }
    assert_eq!(
        flattened.len(),
        expected.len(),
        "flattened entry count mismatch for limit={limit}"
    );
    for (idx, (got, want)) in flattened.iter().zip(expected.iter()).enumerate() {
        assert_eq!(got, want, "entry mismatch at index {idx} (limit={limit})");
    }
}

fn flatten_item(item: &Value, out: &mut Vec<OracleEntry>, seen: &mut BTreeSet<String>) {
    let project_id = item["project_id"].as_str().unwrap().to_owned();
    if item["category"] == "edit_group" {
        let refs = item["source_refs"].as_array().unwrap();
        assert_eq!(item["grouped_count"].as_u64().unwrap() as usize, refs.len());
        assert_eq!(item["actionable"], false);
        for sref in refs {
            let eid = sref["event_id"].as_str().unwrap().to_owned();
            assert!(seen.insert(eid.clone()), "duplicate event_id {eid}");
            out.push(OracleEntry {
                event_id: eid,
                project_id: project_id.clone(),
                category: "low_value_edit".into(),
                actionable: false,
                source_ref: sref.clone(),
            });
        }
        return;
    }
    let eid = item["id"].as_str().unwrap().to_owned();
    assert!(seen.insert(eid.clone()), "duplicate event_id {eid}");
    out.push(OracleEntry {
        event_id: eid,
        project_id,
        category: item["category"].as_str().unwrap().to_owned(),
        actionable: item["actionable"].as_bool().unwrap(),
        source_ref: item["source_ref"].clone(),
    });
}

async fn seed_mixed_workload(pool: &PgPool, projects: &[String]) {
    let mut steps: Vec<(&str, &str, &str, Value)> = Vec::new();
    for p in projects {
        let task_p = json!({"task_id": format!("task-{p}")});
        let att_p = json!({"task_id": format!("task-{p}"), "attempt_id": format!("att-{p}")});
        let wait_p = json!({"task_id": format!("task-{p}"), "attempt_id": format!("att-{p}"), "waiting_for_resource": "pg"});
        steps.extend([
            (p.as_str(), "task_edited", "task", task_p.clone()),
            (p.as_str(), "task_edited", "task", task_p.clone()),
            (p.as_str(), "delivery_heartbeat_noise", "task", task_p),
            (p.as_str(), "work_claimed", "task", att_p.clone()),
            (p.as_str(), "work_checkpoint", "task", att_p),
            (p.as_str(), "work_checkpoint", "task", wait_p),
            (p.as_str(), "project_noise_ignored", "project", json!({})),
            (p.as_str(), "policy_updated", "project", json!({})),
        ]);
    }
    // Add a long run of 450 filtered noise events before a final actionable event to test empty pages.
    for _ in 0..450 {
        steps.push((&projects[0], "unclassified_noise", "task", json!({})));
    }
    steps.push((
        &projects[projects.len() - 1],
        "work_submitted",
        "task",
        json!({"task_id": format!("task-{}", projects[projects.len() - 1]), "manifest_id": "man-final"}),
    ));
    insert_events_batch(pool, &steps).await;
}

async fn append_concurrent_round(pool: &PgPool, slice: &[String], worker: usize, round: i64) {
    let p = &slice[(round as usize) % slice.len()];
    let task = format!("task-{p}");
    let steps = vec![
        (p.as_str(), "task_edited", "task", json!({"task_id": task})),
        (
            p.as_str(),
            "noise_event_skip",
            "task",
            json!({"task_id": task}),
        ),
        (
            p.as_str(),
            "work_claimed",
            "task",
            json!({"task_id": task, "attempt_id": format!("att-{worker}-{round}")}),
        ),
        (p.as_str(), "task_edited", "task", json!({"task_id": task})),
    ];
    insert_events_batch(pool, &steps).await;
}

async fn insert_events_batch(pool: &PgPool, steps: &[(&str, &str, &str, Value)]) {
    let entity_ids: Vec<String> = steps
        .iter()
        .map(|(project, _, ekind, _)| {
            if *ekind == "project" {
                (*project).to_owned()
            } else {
                format!("task-{project}")
            }
        })
        .collect();
    let entries: Vec<SeedEvent<'_>> = steps
        .iter()
        .zip(entity_ids.iter())
        .map(|((proj, kind, ekind, payload), entity)| SeedEvent {
            proj,
            entity: entity.as_str(),
            ekind,
            kind,
            vis: "project",
            vkey: None,
            payload: payload.clone(),
        })
        .collect();
    append_seed_events(pool, &entries).await;
}

async fn build_oracle(
    pool: &PgPool,
    projects: &[String],
    after_seq: i64,
    head_seq: i64,
) -> Vec<OracleEntry> {
    type Row = (String, String, String, String, String, Value);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id::text, project_id::text, COALESCE(entity_id::text,''),
                COALESCE(entity_kind,''), kind, payload
         FROM checklist.events
         WHERE project_id = ANY($1::text[]) AND seq > $2 AND seq <= $3
         ORDER BY seq ASC",
    )
    .bind(projects)
    .bind(after_seq)
    .bind(head_seq)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter().filter_map(oracle_entry_from_row).collect()
}

fn oracle_entry_from_row(
    row: (String, String, String, String, String, Value),
) -> Option<OracleEntry> {
    let (id, project_id, entity_id, entity_kind, kind, payload) = row;
    let (category, actionable) = oracle_classify(&entity_kind, &kind, &payload)?;
    let mut sref = json!({
        "event_id": id,
        "entity_kind": entity_kind,
        "entity_id": entity_id,
        "project_id": project_id,
    });
    for key in ["attempt_id", "manifest_id", "task_id"] {
        if let Some(v) = payload[key].as_str() {
            sref[key] = json!(v);
        }
    }
    Some(OracleEntry {
        event_id: id,
        project_id,
        category: category.into(),
        actionable,
        source_ref: sref,
    })
}

fn oracle_classify(entity_kind: &str, kind: &str, payload: &Value) -> Option<(&'static str, bool)> {
    if entity_kind == "project" && kind != "policy_updated" {
        return None;
    }
    match kind {
        "work_claimed" => Some(("ownership", true)),
        "work_submitted" => Some(("outcome", true)),
        "policy_updated" => Some(("direction", true)),
        "task_edited" => Some(("low_value_edit", false)),
        "work_checkpoint" => {
            if payload["waiting_for_resource"]
                .as_str()
                .is_some_and(|w| !w.is_empty())
            {
                Some(("blocker", true))
            } else {
                Some(("low_value_edit", false))
            }
        }
        _ => None,
    }
}
