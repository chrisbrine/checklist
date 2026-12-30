use crate::identity_fixture::Fixture;
use checklist_store_backup_records::prune_retired_capture_locators;
use sqlx::PgPool;
use uuid::Uuid;

async fn seed_locator_objects(pool: &PgPool, ids: [Uuid; 3]) {
    for id in ids {
        sqlx::query(
            "INSERT INTO checklist.objects(id, object_series_id, kind, revision, object_version, \
             bucket, object_key, bucket_role, display_name, size, sha256, state, created_at, updated_at) \
             VALUES($1, $1, 'attachment', 1, 1, 'b', $1::text, 'managed', 'f', 10, sha256($1::text::bytea), 'available', now(), now())",
        )
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }
}

async fn seed_retired_and_live_locators(pool: &PgPool, ids: [Uuid; 3]) {
    sqlx::raw_sql(
        r#"INSERT INTO checklist.backup_generations(id, revision, state, created_at) VALUES
               ('bg-ret-empty', 1, 'retired', '2026-11-01T00:00:00Z'),
               ('bg-ret-full', 1, 'retired', '2026-11-02T00:00:00Z'),
               ('bg-live', 1, 'complete', '2026-11-03T00:00:00Z');
           INSERT INTO checklist.backup_capture_barriers(backup_id, state, source_head, source_snapshot_digest) VALUES
               ('bg-ret-empty', 'aborted', NULL, NULL),
               ('bg-ret-full', 'aborted', NULL, NULL),
               ('bg-live', 'published', 1, sha256('h'::bytea));"#,
    )
    .execute(pool)
    .await
    .unwrap();
    for (bg, obj) in [
        ("bg-ret-full", ids[0]),
        ("bg-ret-full", ids[1]),
        ("bg-ret-full", ids[2]),
        ("bg-live", ids[0]),
        ("bg-live", ids[1]),
    ] {
        sqlx::query(
            "INSERT INTO checklist.backup_capture_locators(backup_id, object_id, size, sha256, locator) \
             VALUES($1, $2, 10, sha256('x'::bytea), '{}'::jsonb)",
        )
        .bind(bg)
        .bind(obj)
        .execute(pool)
        .await
        .unwrap();
    }
}

pub(crate) async fn retired_locators_skips_drained_generations_and_keeps_live() {
    let fixture = Fixture::new().await;
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    seed_locator_objects(&fixture.pool, ids).await;
    seed_retired_and_live_locators(&fixture.pool, ids).await;

    let mut conn = fixture.pool.acquire().await.unwrap();
    assert_eq!(prune_retired_capture_locators(&mut conn, 2).await.unwrap(), 2);
    assert_eq!(prune_retired_capture_locators(&mut conn, 10).await.unwrap(), 1);
    assert_eq!(prune_retired_capture_locators(&mut conn, 10).await.unwrap(), 0);
    let live_left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_capture_locators WHERE backup_id = 'bg-live'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(live_left, 2, "live generation locators must stay untouched");

    let preview_idx: String = sqlx::query_scalar(
        "SELECT pg_get_indexdef(c.oid) FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'checklist' AND c.relname = 'operations_restore_preview_idx'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert!(preview_idx.contains("restore_preview"), "missing restore_preview predicate: {preview_idx}");
}
