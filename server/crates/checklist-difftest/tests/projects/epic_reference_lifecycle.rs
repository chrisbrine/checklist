//! CL-693: object lifecycle columns stay out of the Epic-reference index, and
//! an update that cannot change a row's tokens does not rebuild its index.
//! The 070218 trigger is the reference: every token it indexes for an object,
//! except the masked retain_until value, must stay indexed.

use crate::epic_reference_trigger::{Snapshot, exec, open_db_at, snapshot};
use sqlx::PgPool;

/// The trigger before CL-693.
const OLD_TRIGGER: i64 = 70218;
/// Managed objects of the large ticket; CL-532 had 39.
const OBJECTS: i64 = 45;

async fn seed(pool: &PgPool) {
    // to_jsonb renders a timestamp in the session time zone.
    exec(
        pool,
        "SET TIME ZONE 'UTC';
         DO $$ BEGIN EXECUTE format('ALTER DATABASE %I SET TimeZone = %L', current_database(), 'UTC'); END $$;",
    )
    .await;
    exec(
        pool,
        &format!(
            r#"INSERT INTO checklist.projects (id, revision, name, key_prefix, agent_rule_changes,
                   policy_revision, taxonomy_revision, settings_revision, context_revision, closed_days,
                   next_ticket_number, next_epic_number, next_triage_number)
               VALUES ('p1', 1, 'P1', 'PA', 'allowed', 1, 1, 1, 1, 15, 1, 1, 1);
               INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
               VALUES ('p1', 'review', 1, 'Review', 'review', 1), ('p1', 'done', 1, 'Done', 'done', 2);
               INSERT INTO checklist.epics (project_id, id, key, revision, name)
               VALUES ('p1', 'epic-a', 'PA-E1', 1, 'A'), ('p1', 'epic-b', 'PA-E2', 1, 'B');
               INSERT INTO checklist.tickets (project_id, id, key, revision, epic_id, status_id, title,
                   kind, priority, readiness, created_at, updated_at)
               VALUES ('p1', 't-many', 'PA-1', 1, 'epic-a', 'review', 'many', 'work', 'normal', 'ready',
                       '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'),
                      ('p1', 't-one', 'PA-2', 1, 'epic-a', 'review', 'one', 'work', 'normal', 'ready',
                       '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z');
               -- Every string column names an Epic or the ticket. The last object's
               -- display name is the text its retain_until will have.
               INSERT INTO checklist.objects (id, object_series_id, project_id, ticket_id, kind,
                   revision, object_version, bucket, object_key, bucket_role, provider_version,
                   display_name, size, sha256, state, created_at, updated_at)
               SELECT id, id, 'p1', t, 'epic-b', 1, 1, 'epic-a', 'epic-a/' || n, 'managed', 't-many',
                      CASE WHEN n = {OBJECTS} THEN '2026-12-17T00:00:00+00:00' ELSE 'epic-b' END,
                      8, sha256(n::text::bytea), 'available', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'
               FROM (SELECT ('00000000-0000-4000-8000-' || lpad(n::text, 12, '0'))::uuid AS id,
                            CASE WHEN n > {OBJECTS} THEN 't-one' ELSE 't-many' END AS t, n
                     FROM generate_series(1, {OBJECTS} + 1) n) objects;"#
        ),
    )
    .await;
}

const CLOSE_MANY: &str = "UPDATE checklist.tickets SET status_id = 'done', revision = revision + 1,
     closed_at = '2026-12-02T00:00:00Z', close_activity_at = '2026-12-02T00:00:00Z'
     WHERE project_id = 'p1' AND id = 't-many'";
const CLOSE_ONE: &str = "UPDATE checklist.tickets SET status_id = 'done', revision = revision + 1,
     closed_at = '2026-12-02T00:00:00Z', close_activity_at = '2026-12-02T00:00:00Z'
     WHERE project_id = 'p1' AND id = 't-one'";

/// The 070218 index without each object's indexed retain_until value, unless
/// another column of that object carries the same text.
async fn without_retain_until(pool: &PgPool) -> Snapshot {
    exec(
        pool,
        r#"CREATE TEMP TABLE kept_refs AS SELECT * FROM checklist.epic_incoming_refs e
           WHERE NOT EXISTS (
             SELECT FROM checklist.objects o CROSS JOIN LATERAL (SELECT to_jsonb(o) AS doc) row_doc
             WHERE e.source_kind = 'record'
               AND e.source_id = checklist.epic_reference_source_id('objects', 'record', row_doc.doc)
               AND e.target = (row_doc.doc->>'retain_until') COLLATE "C"
               AND NOT EXISTS (SELECT FROM jsonb_each(row_doc.doc - 'retain_until') other
                   WHERE other.key = e.target OR (jsonb_typeof(other.value) = 'string'
                         AND (other.value #>> '{}') = e.target)))"#,
    )
    .await;
    let refs = sqlx::query_as(
        r#"SELECT source_kind, source_id::text, source_project_id::text, target::text FROM kept_refs
           ORDER BY source_project_id NULLS FIRST, source_kind COLLATE "C",
                    source_id COLLATE "C", target COLLATE "C""#,
    )
    .fetch_all(pool)
    .await
    .unwrap();
    exec(pool, "DROP TABLE pg_temp.kept_refs").await;
    (refs, snapshot(pool).await.1)
}

async fn step(before: &PgPool, after: &PgPool, label: &str, sql: &str) {
    exec(before, sql).await;
    exec(after, sql).await;
    assert_eq!(
        snapshot(after).await,
        without_retain_until(before).await,
        "object references diverged from the 070218 index at {label}"
    );
}

/// Differential: the same object lifecycle under the 070218 trigger and the
/// current one gives the same index, except the masked retain_until values.
/// Then a 070218 store upgrades to exactly the current index.
pub(crate) async fn lifecycle_columns_leave_every_reference_indexed() {
    let before = open_db_at(Some(OLD_TRIGGER)).await;
    let after = open_db_at(None).await;
    seed(&before).await;
    seed(&after).await;
    for (label, sql) in LIFECYCLE {
        step(&before, &after, label, sql).await;
    }
    assert_masked_then_upgrade(&before, &after).await;
}

/// Close, object updates (hold, a string column, Trash), reopen, close again
/// and delete, on the ticket with 45 objects.
const LIFECYCLE: [(&str, &str); 6] = [
    ("seed", "SELECT 1"),
    ("close", CLOSE_MANY),
    (
        "object updates",
        "UPDATE checklist.objects SET hold = true WHERE ticket_id = 't-many';
         UPDATE checklist.objects SET display_name = 'epic-a', revision = revision + 1
         WHERE ticket_id = 't-many' AND object_key = 'epic-a/1';
         UPDATE checklist.objects SET state = 'trashed', trash_key = 'epic-b/trash/2',
             trashed_at = '2026-12-03T00:00:00Z', trash_expires_at = '2027-01-03T00:00:00Z'
         WHERE ticket_id = 't-many' AND object_key = 'epic-a/2';",
    ),
    (
        "reopen",
        "UPDATE checklist.tickets SET status_id = 'review', closed_at = NULL
         WHERE project_id = 'p1' AND id = 't-many';",
    ),
    ("close again", CLOSE_MANY),
    (
        "delete",
        "DELETE FROM checklist.objects WHERE ticket_id = 't-many' AND object_key = 'epic-a/3';",
    ),
];

/// Only the object whose display name has its retain_until text keeps that
/// token; a 070218 store upgrades to exactly the current index.
async fn assert_masked_then_upgrade(before: &PgPool, after: &PgPool) {
    let masked: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM checklist.epic_incoming_refs e JOIN checklist.objects o
             ON e.source_id = checklist.epic_reference_source_id('objects', 'record', to_jsonb(o))
            AND e.target = (to_jsonb(o)->>'retain_until') COLLATE "C""#,
    )
    .fetch_one(after)
    .await
    .unwrap();
    assert_eq!(
        masked, 1,
        "only the object whose display name is that text keeps it"
    );
    checklist_store_core::migrate(before)
        .await
        .expect("upgrade a 070218 store");
    assert_eq!(
        snapshot(before).await,
        snapshot(after).await,
        "upgrade backfill"
    );
}

/// Index rows read, inserted and deleted by this transaction so far.
async fn index_work(pool: &mut sqlx::PgConnection) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT coalesce(idx_scan, 0), n_tup_ins, n_tup_del FROM pg_stat_xact_user_tables
         WHERE relid = 'checklist.epic_incoming_refs'::regclass",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The index work of `sql` in its own transaction, rolled back.
async fn work_of(pool: &PgPool, sql: &str) -> (i64, i64, i64) {
    let mut tx = pool.begin().await.unwrap();
    let start = index_work(&mut tx).await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut *tx)
        .await
        .unwrap();
    let end = index_work(&mut tx).await;
    tx.rollback().await.unwrap();
    (end.0 - start.0, end.1 - start.1, end.2 - start.2)
}

/// Index work to close the ticket with 45 objects and the one with one.
async fn closing_work(up_to: Option<i64>) -> (PgPool, (i64, i64, i64), (i64, i64, i64)) {
    let pool = open_db_at(up_to).await;
    seed(&pool).await;
    let many = work_of(&pool, CLOSE_MANY).await;
    let one = work_of(&pool, CLOSE_ONE).await;
    (pool, many, one)
}

/// Regression: completing a ticket does the same index work with one managed
/// object as with 45, and a lifecycle-only object update does none. Under the
/// 070218 trigger the same comparison fails: it rebuilt each object's index
/// when retain_until was set.
pub(crate) async fn closing_a_ticket_skips_its_objects_index() {
    let (_, old_many, old_one) = closing_work(Some(OLD_TRIGGER)).await;
    assert!(
        old_many.0 > old_one.0 + OBJECTS,
        "the 070218 baseline rebuilt each object: {old_many:?} vs {old_one:?}"
    );
    let (pool, many, one) = closing_work(None).await;
    assert_eq!(
        many, one,
        "index work grew with the ticket's {OBJECTS} objects"
    );
    assert_eq!(
        work_of(&pool, RETAIN_ONLY).await,
        (0, 0, 0),
        "{RETAIN_ONLY}"
    );
    assert_eq!(work_of(&pool, HOLD_ONLY).await, (0, 0, 0), "{HOLD_ONLY}");
    assert_retain_until_exact(&pool).await;
}

const RETAIN_ONLY: &str =
    "UPDATE checklist.objects SET retain_until = '2026-12-20T00:00:00Z' WHERE ticket_id = 't-many'";
const HOLD_ONLY: &str =
    "UPDATE checklist.objects SET hold = true, revision = revision + 1 WHERE ticket_id = 't-many'";

/// Closing sets retain_until to closed_at + closed_days on every object.
async fn assert_retain_until_exact(pool: &PgPool) {
    exec(pool, CLOSE_MANY).await;
    let exact: bool = sqlx::query_scalar(
        "SELECT bool_and(o.retain_until = t.closed_at + interval '15 days') AND count(*) = $1
         FROM checklist.objects o JOIN checklist.tickets t ON (t.project_id, t.id) = (o.project_id, o.ticket_id)
         WHERE t.id = 't-many'",
    )
    .bind(OBJECTS)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(
        exact,
        "retain_until is closed_at + closed_days on every object"
    );
}

/// Two attachments on objects of t-many; the second object's removal is
/// admitted. 5,000 more objects make a scan of the objects table visible.
const HOLD_SEED: &str = r#"
    INSERT INTO checklist.objects (id, object_series_id, project_id, ticket_id, kind, revision,
        object_version, bucket, object_key, bucket_role, display_name, size, sha256, state,
        created_at, updated_at)
    SELECT id, id, 'p1', 't-one', 'attachment', 1, 1, 'fixture', 'bulk/' || n, 'managed',
           'bulk', 8, sha256(n::text::bytea), 'available', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z'
    FROM (SELECT gen_random_uuid() AS id, n FROM generate_series(1, 5000) n) bulk;
    INSERT INTO checklist.attachments (project_id, id, revision, task_id, artifact_id, name, mode,
        availability, sha256, size, created_at)
    VALUES ('p1', 'att-free', 1, 't-many', 'att-free', 'free.bin', 'managed', 'available',
            sha256('f'::bytea), 8, '2026-12-01T00:00:00Z'),
           ('p1', 'att-removing', 1, 't-many', 'att-removing', 'gone.bin', 'managed', 'available',
            sha256('g'::bytea), 8, '2026-12-01T00:00:00Z');
    INSERT INTO checklist.object_references (object_id, ref_kind, ref_id, representation,
        project_id, ticket_id, active)
    VALUES ('00000000-0000-4000-8000-000000000001', 'attachment', 'att-free', 'original', 'p1', 't-many', true),
           ('00000000-0000-4000-8000-000000000002', 'attachment', 'att-removing', 'original', 'p1', 't-many', true);
    INSERT INTO checklist.object_removal_intents (id, object_id, live_revision, live_locator,
        trash_locator, state, admitted_at)
    VALUES (gen_random_uuid(), '00000000-0000-4000-8000-000000000002', 1, '{}', '{}', 'admitted',
            '2026-12-02T00:00:00Z');
    ANALYZE checklist.objects, checklist.object_references;"#;

fn hold(attachment: &str) -> String {
    format!(
        "INSERT INTO checklist.storage_holds (id, project_id, attachment_id, revision, kind, state, details)
         VALUES ('hold-{attachment}', 'p1', '{attachment}', 1, 'backup', 'active', '{{}}')"
    )
}

/// Sequential scans of the objects table by `sql`, rolled back.
async fn object_scans(pool: &PgPool, sql: &str) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut *tx)
        .await
        .unwrap();
    let scans = sqlx::query_scalar(
        "SELECT coalesce(seq_scan, 0) FROM pg_stat_xact_user_tables
         WHERE relid = 'checklist.objects'::regclass",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    scans
}

/// The hold fence refuses and admits exactly as the 070218 fence did, and
/// finds an attachment's objects through the reference index instead of
/// testing every object.
pub(crate) async fn hold_fence_reads_only_covered_objects() {
    check_hold_fence(Some(OLD_TRIGGER), true).await;
    check_hold_fence(None, false).await;
}

async fn check_hold_fence(up_to: Option<i64>, scans_objects: bool) {
    let pool = open_db_at(up_to).await;
    seed(&pool).await;
    exec(&pool, HOLD_SEED).await;
    let refused = sqlx::raw_sql(sqlx::AssertSqlSafe(hold("att-removing")))
        .execute(&pool)
        .await
        .expect_err("a hold on an object with admitted removal");
    let code = refused.as_database_error().and_then(|db| db.code());
    assert_eq!(code.as_deref(), Some("55000"), "{up_to:?}: {refused}");
    let scans = object_scans(&pool, &hold("att-free")).await;
    assert_eq!(scans > 0, scans_objects, "{up_to:?}: {scans} object scans");
}

/// Objects rewritten by saving the closed policy with `days` (rolled back),
/// and whether every object of the closed ticket then has closed_at + days.
async fn policy_save(pool: &PgPool, days: i32) -> (i64, bool) {
    use checklist_store_retention::retention_records as retention;
    let mut tx = pool.begin().await.unwrap();
    // The view also holds this backend's unflushed counts of earlier
    // transactions, so take the difference across the save.
    let before = object_updates(&mut tx).await;
    let mut policy = retention::closed_policy(&mut tx, "p1").await.unwrap();
    policy.closed_days = days;
    retention::save_closed_policy(&mut tx, "p1", policy)
        .await
        .unwrap();
    let rewritten = object_updates(&mut tx).await - before;
    let exact = sqlx::query_scalar(
        "SELECT bool_and(o.retain_until = t.closed_at + $1 * interval '24 hours')
         FROM checklist.objects o JOIN checklist.tickets t ON (t.project_id, t.id) = (o.project_id, o.ticket_id)
         WHERE t.id = 't-many'",
    )
    .bind(days)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    (rewritten, exact)
}

/// Saving the closed policy rewrites only objects whose retain_until changes:
/// none when closed_days stays, and each object once when it changes.
pub(crate) async fn policy_save_rewrites_only_changed_retain_until() {
    let pool = open_db_at(None).await;
    seed(&pool).await;
    exec(&pool, CLOSE_MANY).await;
    assert_eq!(
        policy_save(&pool, 15).await,
        (0, true),
        "unchanged closed_days"
    );
    assert_eq!(
        policy_save(&pool, 16).await,
        (OBJECTS, true),
        "closed_days 15 -> 16"
    );
}

async fn object_updates(db: &mut sqlx::PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT n_tup_upd FROM pg_stat_xact_user_tables WHERE relid = 'checklist.objects'::regclass",
    )
    .fetch_one(db)
    .await
    .unwrap()
}
