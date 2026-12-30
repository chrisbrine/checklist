//! CL-1005 Round 1 Rework (`f-shape-keys-unfiltered-exists`):
//! Proves `schedule.sql` and `objects.sql` (`$3=false` and `$3=true`) never falsely flag
//! orphaned shape keys, `source_kind='event'` shape keys, own/excluded source IDs, or stale
//! L3 shape keys under online L0 rollback, while live foreign `source_kind='record'` shape
//! keys still trigger `retained_reference` / `shared_reference` / `held`.
use crate::consumers::{schedule, set_readers};
use crate::cutover::seeded;
use crate::live::rebuild_l0_and_validate;
use crate::oracle::{count, exec};
use sqlx::PgPool;

const OBJECTS: &str = concat!(
    "SELECT x.object_key || ':' || coalesce(x.reason, '-') FROM (",
    "WITH target_objects AS NOT MATERIALIZED (
        SELECT * FROM checklist.objects
        WHERE project_id=$1 AND ticket_id=$2 AND bucket_role='managed' AND state='available'
    ) ",
    include_str!("../../../checklist-store-retention/src/retention_records/objects.sql"),
    ") x ORDER BY 1"
);

const OBJ2_KEY: &str = "proj-a/obj-2";
const OBJ5_KEY: &str = "proj-a/obj-5";
const ATT5_ID: &str = "att-o5";

async fn seed_attached_obj5(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.objects (id, object_series_id, project_id, ticket_id, kind, revision,
            object_version, bucket, bucket_role, object_key, display_name, size, sha256, state,
            retain_until, created_at, updated_at)
         VALUES ('c1782000-0000-4000-8000-000000000005', 'c1782000-0000-4000-8000-000000000105',
            'proj-a', 't-closed', 'attachment', 1, 1, 'managed', 'managed', 'proj-a/obj-5', 'obj-5',
            1, sha256(convert_to('obj-5', 'UTF8')), 'available', '2026-11-03T00:00:00Z',
            '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z');
         INSERT INTO checklist.attachments (project_id, id, revision, task_id, name, mode,
            availability, size, sha256, unlinked, keep_original, details)
         VALUES ('proj-a', 'att-o5', 1, 't-closed', 'obj-5', 'managed', 'available', 1,
            sha256(convert_to('obj-5', 'UTF8')), false, false, '{}');
         INSERT INTO checklist.object_references (object_id, ref_kind, ref_id, representation,
            project_id, ticket_id, active)
         VALUES ('c1782000-0000-4000-8000-000000000005', 'attachment', 'att-o5', 'original',
            'proj-a', 't-closed', true);",
    )
    .await;
}

async fn schedule_obj2(pool: &PgPool) -> String {
    let manifest = schedule(pool).await.expect("schedule manifest");
    manifest
        .split(',')
        .find(|entry| entry.starts_with("obj-2:"))
        .unwrap_or_else(|| panic!("missing obj-2 in manifest: {manifest}"))
        .to_owned()
}

async fn objects_reason(pool: &PgPool, key: &str, archive_mode: bool, owned_sources: &[String]) -> String {
    let none: &[String] = &[];
    let rows: Vec<String> = sqlx::query_scalar(OBJECTS)
        .bind("proj-a")
        .bind("t-closed")
        .bind(archive_mode)
        .bind(none)
        .bind(100_i64)
        .bind(None::<uuid::Uuid>)
        .bind(owned_sources)
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter()
        .find(|row| row.starts_with(&format!("{key}:")))
        .unwrap_or_else(|| panic!("missing {key} in objects.sql (archive={archive_mode})"))
}

async fn shape_key_count(pool: &PgPool, target: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.epic_ref_shape_keys h
         JOIN checklist.epic_ref_targets t ON t.id = h.target
         WHERE t.target = $1",
    )
    .bind(target)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn assert_all_clear(pool: &PgPool, owned: &[String], step: &str) {
    assert_eq!(schedule_obj2(pool).await, "obj-2:-:eligible", "{step}: schedule");
    assert_eq!(objects_reason(pool, OBJ2_KEY, false, owned).await, "proj-a/obj-2:-", "{step}: obj");
    assert_eq!(objects_reason(pool, OBJ5_KEY, true, owned).await, "proj-a/obj-5:-", "{step}: att");
}

async fn verify_orphan_shape_keys(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
         VALUES ('wf-orphan-sk', 'proj-a', 'note', 1, 'open',
                 jsonb_build_object('proj-a/obj-2', 1, 'att-o5', 1));
         DELETE FROM checklist.workflow_records WHERE id = 'wf-orphan-sk';",
    )
    .await;
    assert!(shape_key_count(pool, OBJ2_KEY).await >= 1);
    assert!(shape_key_count(pool, ATT5_ID).await >= 1);
    assert_all_clear(pool, &[], "orphan-shape-keys").await;
}

async fn verify_event_shape_keys(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.event_ids (id, seq, occurred_at)
         VALUES ('ev-sk-guard', 9901, '2026-12-20T00:00:00Z');
         INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind,
            visibility, payload)
         VALUES (9901, '2026-12-20T00:00:00Z', 'ev-sk-guard', 'proj-a', 't-closed', 'owner',
            'note', 'project', jsonb_build_object('proj-a/obj-2', 1, 'att-o5', 1));",
    )
    .await;
    assert_all_clear(pool, &[], "event-shape-keys").await;
}

async fn verify_own_and_excluded_shape_keys(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.storage_holds (id, project_id, object_id, revision, kind, state,
            expires_at, details)
         VALUES ('hold-sk-own', 'proj-a', 'c1782000-0000-4000-8000-000000000002', 1, 'reader',
            'released', NULL, jsonb_build_object('proj-a/obj-2', 1));
         UPDATE checklist.attachments SET details = jsonb_build_object('att-o5', 1)
         WHERE project_id = 'proj-a' AND id = 'att-o5';",
    )
    .await;
    assert_eq!(schedule_obj2(pool).await, "obj-2:-:eligible");
    assert_eq!(objects_reason(pool, OBJ5_KEY, true, &[]).await, "proj-a/obj-5:-");
    exec(pool, "DELETE FROM checklist.storage_holds WHERE id = 'hold-sk-own'").await;

    exec(
        pool,
        "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
         VALUES ('wf-owned-sk', 'proj-a', 'note', 1, 'open', jsonb_build_object('proj-a/obj-2', 1));",
    )
    .await;
    let owned_src: String = sqlx::query_scalar(
        "SELECT checklist.epic_reference_source_id('workflow_records','record',jsonb_build_object('id','wf-owned-sk'))::text",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(objects_reason(pool, OBJ2_KEY, false, &[owned_src]).await, "proj-a/obj-2:-");
    exec(pool, "DELETE FROM checklist.workflow_records WHERE id = 'wf-owned-sk'").await;
}

async fn verify_live_foreign_shape_keys(pool: &PgPool) {
    exec(
        pool,
        "INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
         VALUES ('wf-foreign-sk', 'proj-b', 'note', 1, 'open',
                 jsonb_build_object('proj-a/obj-2', 1, 'att-o5', 1));",
    )
    .await;
    assert_eq!(schedule_obj2(pool).await, "obj-2:retained_reference:held");
    assert_eq!(objects_reason(pool, OBJ2_KEY, false, &[]).await, "proj-a/obj-2:shared_reference");
    assert_eq!(objects_reason(pool, OBJ5_KEY, true, &[]).await, "proj-a/obj-5:held");
}

async fn verify_l0_rollback_shape_keys(pool: &PgPool) {
    rebuild_l0_and_validate(pool).await;
    set_readers(pool, "l0").await;
    assert_eq!(schedule_obj2(pool).await, "obj-2:retained_reference:held");
    exec(
        pool,
        "DELETE FROM checklist.epic_incoming_refs WHERE target IN ('proj-a/obj-2', 'att-o5')",
    )
    .await;
    let stale_l3 = count(
        pool,
        "SELECT count(*) FROM checklist.epic_ref_shape_keys h
         JOIN checklist.epic_ref_targets t ON t.id = h.target
         WHERE t.target IN ('proj-a/obj-2', 'att-o5')",
    )
    .await;
    assert!(stale_l3 >= 2, "stale L3 shape keys must still exist");
    assert_all_clear(pool, &[], "l0-ignores-stale-l3-shape-keys").await;
    set_readers(pool, "l3").await;
}

pub(crate) async fn shape_keys_enforce_record_exclusions_and_l0_gate() {
    let pool = seeded().await;
    seed_attached_obj5(&pool).await;
    assert_all_clear(&pool, &[], "baseline").await;
    verify_orphan_shape_keys(&pool).await;
    verify_event_shape_keys(&pool).await;
    verify_own_and_excluded_shape_keys(&pool).await;
    verify_live_foreign_shape_keys(&pool).await;
    verify_l0_rollback_shape_keys(&pool).await;
}
