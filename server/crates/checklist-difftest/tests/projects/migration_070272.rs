//! CL-1005 regression tests for migration 070272:
//! forward upgrade indexes & backfills, denormalized `tickets.status_reason` trigger
//! sync/clear/monotonicity, `object_byte_counters` parity, `epic_refs_to_values`/`keys`
//! split, and CL-996 `prune_retired_capture_locators` drained-generation skipping.

use crate::epic_reference_trigger::{exec, migrate_to, open_db_at};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

async fn seed_base_project(pool: &PgPool) {
    exec(
        pool,
        r#"INSERT INTO checklist.projects (
               id, revision, name, key_prefix, agent_rule_changes, policy_revision,
               taxonomy_revision, settings_revision, context_revision, closed_days,
               next_ticket_number, next_epic_number, next_triage_number, details
           ) VALUES
               ('p1', 1, 'Proj 1', 'P1', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1,
                '{"epic-key-target": "marker"}'::jsonb),
               ('p2', 1, 'Proj 2', 'P2', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1, '{}'::jsonb);
           INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order) VALUES
               ('p1', 'st-q', 1, 'Queued', 'queued', 1),
               ('p1', 'st-a', 1, 'Active', 'active', 2),
               ('p1', 'st-d', 1, 'Done', 'done', 3);
           INSERT INTO checklist.epics (project_id, id, key, revision, name) VALUES
               ('p1', 'epic-a', 'P1-E1', 1, 'Alpha');
           INSERT INTO checklist.tickets (
               project_id, id, key, revision, epic_id, status_id, title,
               kind, priority, readiness, created_at, updated_at
           ) VALUES
               ('p1', 't1', 'P1-1', 1, 'epic-a', 'st-a', 'Ticket One', 'work', 'normal', 'ready',
                '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z'),
               ('p1', 't2', 'P1-2', 1, 'epic-a', 'st-d', 'Ticket Two', 'work', 'normal', 'ready',
                '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z');"#,
    )
    .await;
}

async fn insert_event(
    pool: &PgPool,
    seq: i64,
    at: &str,
    entity_id: &str,
    kind: &str,
    payload: &str,
) {
    let eid = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.event_ids(id, seq, occurred_at) VALUES($1, $2, $3::timestamptz)")
        .bind(&eid)
        .bind(seq)
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.events(seq, occurred_at, id, project_id, entity_id, actor, kind, \
         entity_kind, entity_revision, visibility, payload) \
         VALUES($1, $2::timestamptz, $3, 'p1', $4, 'owner-1', $5, 'ticket', 1, 'project', $6::jsonb)",
    )
    .bind(seq)
    .bind(at)
    .bind(&eid)
    .bind(entity_id)
    .bind(kind)
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_object_byte_counters_parity(pool: &PgPool, step: &str) {
    let actual: Vec<(String, i64)> = sqlx::query_as(
        "SELECT project_key, total_bytes FROM checklist.object_byte_counters ORDER BY project_key COLLATE \"C\"",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let expected: Vec<(String, i64)> = sqlx::query_as(
        "SELECT COALESCE(project_id, '') AS project_key, SUM(size)::bigint AS total_bytes \
         FROM checklist.objects WHERE bucket_role = 'managed' AND state = 'available' \
         GROUP BY 1 HAVING SUM(size) > 0 ORDER BY COALESCE(project_id, '') COLLATE \"C\"",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(actual, expected, "object_byte_counters mismatch at {step}");
}

async fn assert_070272_indexes(pool: &PgPool) {
    let dropped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname = 'checklist' AND indexname = 'human_requests_outstanding_idx'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(dropped, 0, "human_requests_outstanding_idx must be dropped");

    for (name, must_contain) in [
        ("reviews_project_recent_idx", "(project_id, created_at DESC, id DESC)"),
        ("event_ids_seq_key", "INCLUDE (occurred_at)"),
        ("commands_expire_idx", "replay_until IS NOT NULL"),
        ("operations_incarnation_idx", "(incarnation, principal, command_id)"),
        ("events_project_activity_idx", "visibility"),
        ("tickets_trashed_or_purged_idx", "trashed OR purged"),
    ] {
        let def: Option<String> = sqlx::query_scalar(
            "SELECT pg_get_indexdef(c.oid) FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'checklist' AND c.relname = $1",
        )
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap();
        let def = def.unwrap_or_else(|| panic!("missing index {name}"));
        assert!(def.contains(must_contain), "index {name} def `{def}` missing `{must_contain}`");
    }
}

async fn read_status_reason(pool: &PgPool, ticket_id: &str) -> (Option<Value>, i64) {
    sqlx::query_as(
        "SELECT status_reason, status_reason_seq FROM checklist.tickets \
         WHERE project_id = 'p1' AND id = $1",
    )
    .bind(ticket_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn seed_upgrade_objects(pool: &PgPool) {
    exec(
        pool,
        r#"INSERT INTO checklist.objects (
               id, object_series_id, project_id, kind, revision, object_version,
               bucket, object_key, bucket_role, display_name, size, sha256, state,
               trash_key, trashed_at, trash_expires_at, created_at, updated_at
           ) VALUES
               ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000001', 'p1',
                'attachment', 1, 1, 'b', 'k1', 'managed', 'a', 1200, sha256('1'::bytea), 'available',
                NULL, NULL, NULL, now(), now()),
               ('00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000002', NULL,
                'attachment', 1, 1, 'b', 'k2', 'managed', 'b', 300, sha256('2'::bytea), 'available',
                NULL, NULL, NULL, now(), now()),
               ('00000000-0000-4000-8000-000000000003', '00000000-0000-4000-8000-000000000003', 'p1',
                'attachment', 1, 1, 'b', 'k3', 'managed', 'c', 999, sha256('3'::bytea), 'trashed',
                'trash/k3', now(), now() + interval '720 hours', now(), now()),
               ('00000000-0000-4000-8000-000000000004', '00000000-0000-4000-8000-000000000004', 'p1',
                'backup', 1, 1, 'b', 'system/backups/k4', 'operator_recovery', 'd', 777, sha256('4'::bytea), 'available',
                NULL, NULL, NULL, now(), now());"#,
    )
    .await;
}

pub(crate) async fn forward_upgrade_indexes_and_backfills() {
    let pool = open_db_at(Some(70271)).await;
    seed_base_project(&pool).await;
    insert_event(&pool, 10, "2026-11-05T10:00:00Z", "t1", "status_changed", r#"{"reason":"First reason"}"#).await;
    insert_event(&pool, 20, "2026-11-05T11:00:00Z", "t1", "task_transitioned", r#"{"reason":"Second reason","to_status_id":"st-a"}"#).await;
    insert_event(&pool, 30, "2026-11-05T12:00:00Z", "t2", "work_claimed", r#"{"reason":"Initial claim"}"#).await;
    insert_event(&pool, 40, "2026-11-05T13:00:00Z", "t2", "task_completed", r#"{}"#).await;
    seed_upgrade_objects(&pool).await;

    migrate_to(&pool, 70272).await;
    assert_070272_indexes(&pool).await;
    assert_object_byte_counters_parity(&pool, "backfill").await;

    let (r1, s1) = read_status_reason(&pool, "t1").await;
    let r1 = r1.expect("t1 backfilled status_reason");
    assert_eq!((s1, r1["text"].as_str(), r1["to_status_id"].as_str()), (20, Some("Second reason"), Some("st-a")));

    let (r2, s2) = read_status_reason(&pool, "t2").await;
    assert_eq!((s2, r2.is_none()), (40, true));
}

pub(crate) async fn status_reason_trigger_sync_clear_and_epic_masking() {
    let pool = open_db_at(None).await;
    seed_base_project(&pool).await;
    insert_event(&pool, 100, "2026-11-10T10:00:00Z", "t1", "task_transitioned", r#"{"reason":"Waiting on QA","to_status_id":"st-a"}"#).await;
    let (r, seq) = read_status_reason(&pool, "t1").await;
    assert_eq!((seq, r.as_ref().and_then(|v| v["text"].as_str())), (100, Some("Waiting on QA")));

    // Out-of-order lower seq and non-boundary event kinds must not overwrite.
    insert_event(&pool, 50, "2026-11-10T09:00:00Z", "t1", "status_changed", r#"{"reason":"Stale reason"}"#).await;
    insert_event(&pool, 110, "2026-11-10T10:05:00Z", "t1", "note_added", r#"{"reason":"Ignored note"}"#).await;
    let (r, seq) = read_status_reason(&pool, "t1").await;
    assert_eq!((seq, r.as_ref().and_then(|v| v["text"].as_str())), (100, Some("Waiting on QA")));

    // Derived status_reason columns must never enter the epic reference index.
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.epic_refs_from('record', 'tickets/p1/t1', 'p1') \
         WHERE target IN ('status_reason', 'status_reason_seq', 'Waiting on QA')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0, "status_reason columns leaked into epic_refs_from");

    // Whitespace-only reason on a newer boundary event clears status_reason.
    insert_event(&pool, 120, "2026-11-10T10:10:00Z", "t1", "work_released", r#"{"reason":"   "}"#).await;
    let (r, seq) = read_status_reason(&pool, "t1").await;
    assert_eq!((seq, r.is_none()), (120, true));
}

async fn seed_counter_objects(pool: &PgPool) -> [Uuid; 4] {
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for (id, proj, role, state, size) in [
        (ids[0], Some("p1"), "managed", "available", 500_i64),
        (ids[1], Some("p2"), "managed", "available", 800_i64),
        (ids[2], None, "managed", "available", 250_i64),
        (ids[3], Some("p1"), "managed", "uploaded", 400_i64),
    ] {
        sqlx::query(
            "INSERT INTO checklist.objects(id, object_series_id, project_id, kind, revision, object_version, \
             bucket, object_key, bucket_role, display_name, size, sha256, state, created_at, updated_at) \
             VALUES($1, $1, $2, 'attachment', 1, 1, 'b', $1::text, $3, 'f', $4, sha256($1::text::bytea), $5, now(), now())",
        )
        .bind(id).bind(proj).bind(role).bind(size).bind(state)
        .execute(pool).await.unwrap();
    }
    ids
}

pub(crate) async fn object_byte_counters_parity() {
    let pool = open_db_at(None).await;
    seed_base_project(&pool).await;
    let [o1, o2, o3, _] = seed_counter_objects(&pool).await;
    assert_object_byte_counters_parity(&pool, "insert").await;

    sqlx::query("UPDATE checklist.objects SET size = 900 WHERE id = $1").bind(o1).execute(&pool).await.unwrap();
    assert_object_byte_counters_parity(&pool, "resize").await;
    sqlx::query(
        "UPDATE checklist.objects SET state = 'trashed', trash_key = 'trash/' || id::text, \
         trashed_at = now(), trash_expires_at = now() + interval '720 hours' WHERE id = $1",
    )
    .bind(o2).execute(&pool).await.unwrap();
    assert_object_byte_counters_parity(&pool, "trash-zero-delete").await;
    sqlx::query("UPDATE checklist.objects SET project_id = 'p2' WHERE id = $1").bind(o1).execute(&pool).await.unwrap();
    assert_object_byte_counters_parity(&pool, "move-p1-to-p2").await;
    sqlx::query("UPDATE checklist.objects SET project_id = 'p1' WHERE id = $1").bind(o1).execute(&pool).await.unwrap();
    assert_object_byte_counters_parity(&pool, "move-p2-to-p1").await;
    sqlx::query("DELETE FROM checklist.objects WHERE id IN ($1, $2)").bind(o1).bind(o3).execute(&pool).await.unwrap();
    assert_object_byte_counters_parity(&pool, "delete-all").await;
}

pub(crate) async fn epic_refs_value_vs_key_split() {
    let pool = open_db_at(None).await;
    seed_base_project(&pool).await;
    let mut conn = pool.acquire().await.unwrap();

    let val_hits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.epic_refs_to_values('epic-a')",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    let val_in_keys: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.epic_refs_to_keys_if_any('epic-a')",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert!(val_hits > 0 && val_in_keys == 0, "val_hits={val_hits} val_in_keys={val_in_keys}");

    let expected_src: String = sqlx::query_scalar(
        "SELECT checklist.epic_reference_source_id('projects', 'record', to_jsonb(p)) \
         FROM checklist.projects p WHERE p.id = 'p1'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    let key_hits: Vec<String> = sqlx::query_scalar(
        "SELECT source_id FROM checklist.epic_refs_to_keys_if_any('epic-key-target')",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    let key_in_values: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.epic_refs_to_values('epic-key-target')",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    let key_in_union: Vec<String> = sqlx::query_scalar(
        "SELECT source_id FROM checklist.epic_refs_to('epic-key-target')",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    assert_eq!((key_hits, key_in_values, key_in_union), (vec![expected_src.clone()], 0, vec![expected_src]));
}
