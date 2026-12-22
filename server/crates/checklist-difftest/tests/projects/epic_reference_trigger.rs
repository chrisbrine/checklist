use crate::identity_fixture::disposable_pool;
use sqlx::PgPool;
use uuid::Uuid;

pub(crate) type RefRow = (String, String, Option<String>, String);
pub(crate) type Snapshot = (Vec<RefRow>, Vec<RefRow>);

pub(crate) async fn migrate_to(pool: &PgPool, version: i64) {
    let mut migrator = sqlx::migrate!("../checklist-store-core/migrations");
    migrator.dangerous_set_table_name("public._sqlx_migrations");
    let mut conn = pool.acquire().await.unwrap();
    migrator
        .run_direct(Some(version), &mut *conn, false)
        .await
        .expect("migrate through version");
}

pub(crate) async fn open_db_at(up_to: Option<i64>) -> PgPool {
    let pool = disposable_pool("epic-ref").await;
    match up_to {
        Some(v) => migrate_to(&pool, v).await,
        None => checklist_store_core::migrate(&pool).await.expect("migrate"),
    }
    pool
}

pub(crate) async fn has_l0(pool: &PgPool) -> bool {
    sqlx::query_scalar("SELECT to_regclass('checklist.epic_incoming_refs') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(crate) async fn exec(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("SQL failed: {err}\n{sql}"));
}

pub(crate) async fn snapshot(pool: &PgPool) -> Snapshot {
    let refs_sql = if has_l0(pool).await {
        r#"SELECT source_kind, source_id::text, source_project_id::text, target::text
           FROM checklist.epic_incoming_refs
           ORDER BY source_project_id NULLS FIRST, source_kind COLLATE "C", source_id COLLATE "C", target COLLATE "C""#
    } else {
        r#"SELECT s.source_kind::text, s.source_id::text, s.source_project_id::text, t.target::text
           FROM (SELECT e.source, e.target FROM checklist.epic_ref_edges e
                 UNION ALL SELECT s.id, k.target FROM checklist.epic_ref_sources s
                 JOIN checklist.epic_ref_shape_keys k ON k.shape = s.shape) x
           JOIN checklist.epic_ref_sources s ON s.id = x.source
           JOIN checklist.epic_ref_targets t ON t.id = x.target
           ORDER BY s.source_project_id NULLS FIRST, s.source_kind COLLATE "C", s.source_id COLLATE "C", t.target COLLATE "C""#
    };
    let refs: Vec<RefRow> = sqlx::query_as(refs_sql).fetch_all(pool).await.unwrap();
    let unproven: Vec<RefRow> = sqlx::query_as(
        r#"SELECT source_kind, source_id::text, source_project_id::text, reason
           FROM checklist.epic_unproven_sources
           ORDER BY source_project_id NULLS FIRST, source_kind COLLATE "C", source_id COLLATE "C", reason COLLATE "C""#,
    )
    .fetch_all(pool)
    .await
    .unwrap();
    (refs, unproven)
}

async fn assert_parity(before: &PgPool, after: &PgPool, step: &str) {
    assert_eq!(
        snapshot(after).await,
        snapshot(before).await,
        "epic reference tables diverged at {step}"
    );
}

async fn run_both(before: &PgPool, after: &PgPool, step: &str, sql: &str) {
    exec(before, sql).await;
    exec(after, sql).await;
    assert_parity(before, after, step).await;
}

async fn assert_23503(pool: &PgPool, sql: &str, label: &str) {
    let err = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .expect_err(label);
    let code = err.as_database_error().and_then(|db| db.code());
    assert_eq!(code.as_deref(), Some("23503"), "{label}: {err}");
}

async fn incoming_stats(pool: &PgPool) -> (i64, i64) {
    let flush = "SELECT pg_stat_force_next_flush(); SELECT pg_stat_clear_snapshot()";
    exec(pool, flush).await;
    let sql = "SELECT COALESCE(n_tup_ins, 0), COALESCE(n_tup_del, 0) FROM pg_stat_user_tables
         WHERE schemaname = 'checklist' AND relname = CASE
           WHEN to_regclass('checklist.epic_incoming_refs') IS NOT NULL THEN 'epic_incoming_refs'
           ELSE 'epic_ref_edges' END";
    sqlx::query_as(sql).fetch_one(pool).await.unwrap()
}

async fn seed_workload(pool: &PgPool) {
    exec(
        pool,
        r#"INSERT INTO checklist.projects (
               id, revision, name, key_prefix, agent_rule_changes, policy_revision,
               taxonomy_revision, settings_revision, context_revision, closed_days,
               next_ticket_number, next_epic_number, next_triage_number, details
           ) VALUES (
               'proj-a', 1, 'Project Alpha', 'PA', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1,
               jsonb_build_object(
                   'brief', 'Project brief with shared-tok',
                   'k1','v1','k2','v2','k3','v3','k4','v4','k5','v5',
                   'nested', jsonb_build_object('a','alpha','b','beta','c','gamma','d','delta'),
                   'arr', jsonb_build_array('i1','i2','i3','i4','i5','i6','i7','i8','i9','i10')
               )
           ), ('proj-b', 1, 'Project Beta', 'PB', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1, '{}'::jsonb);
           INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order) VALUES
               ('proj-a', 'st-q', 1, 'Queued', 'queued', 1),
               ('proj-a', 'st-a', 1, 'Active', 'active', 2),
               ('proj-b', 'st-bq', 1, 'Queued', 'queued', 1);
           INSERT INTO checklist.epics (project_id, id, key, revision, name) VALUES
               ('proj-a', 'epic-1', 'PA-E1', 1, 'Epic One'),
               ('proj-b', 'epic-b1', 'PB-E1', 1, 'Epic Beta');
           INSERT INTO checklist.tickets (
               project_id, id, key, revision, epic_id, status_id, title, brief, kind,
               readiness, priority, sort_order, created_at, updated_at, details
           ) VALUES (
               'proj-a', 't-1', 'PA-1', 1, 'epic-1', 'st-q', 'dup-token',
               'dup-token unicode é and e' || chr(769), 'work', 'ready', 'high', 10,
               '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z',
               jsonb_build_object(
                   'acceptance', jsonb_build_array('ac1','ac2','ac3','ac4','ac5','ac6','ac7','ac8'),
                   'meta', jsonb_build_object('m1','mv1','m2','mv2','m3','mv3','m4','mv4','m5','mv5'),
                   'b512', repeat('x', 512), 'b513', repeat('y', 513), 'empty_str', ''
               )
           );
           INSERT INTO checklist.attempts (
               project_id, id, revision, task_id, phase, state, started_at, health_progress_at, details
           ) VALUES (
               'proj-a', 'att-1', 1, 't-1', 'implementation', 'active',
               '2026-12-14T00:01:00Z', '2026-12-14T00:01:00Z',
               jsonb_build_object(
                   'file_scopes', jsonb_build_array('a.rs','b.rs','c.rs','d.rs','e.rs'),
                   'checkpoint', jsonb_build_object('id','cp-0','progress','initial')
               )
           );"#,
    )
    .await;
}

async fn run_ticket_and_checkpoint_updates(pool: &PgPool) {
    for step in 1..=10 {
        let status = if step % 2 == 1 { "st-a" } else { "st-q" };
        let sql = format!(
            "UPDATE checklist.projects SET next_ticket_number = {} WHERE id = 'proj-a';
             UPDATE checklist.tickets SET revision = revision + 1, sort_order = {}
             WHERE project_id = 'proj-a' AND id = 't-1';
             UPDATE checklist.tickets SET title = title WHERE project_id = 'proj-a' AND id = 't-1';
             UPDATE checklist.tickets
             SET status_id = '{status}', revision = revision + 1,
                 updated_at = '2026-12-14T01:{step:02}:00Z'
             WHERE project_id = 'proj-a' AND id = 't-1';
             UPDATE checklist.attempts
             SET revision = revision + 1,
                 health_progress_at = '2026-12-14T02:{step:02}:00Z',
                 details = details || jsonb_build_object(
                     'checkpoint', jsonb_build_object('id', 'cp-{step}', 'progress', 'step-{step}')
                 )
             WHERE project_id = 'proj-a' AND id = 'att-1';",
            step + 1,
            10 + step,
        );
        exec(pool, &sql).await;
    }
}

async fn exercise_project_and_duplicate_edges(before: &PgPool, after: &PgPool) {
    let steps = [
        (
            "dup-token-kept",
            "UPDATE checklist.tickets SET title = 'dup-token', brief = 'dup-token' WHERE project_id = 'proj-a' AND id = 't-1';
             UPDATE checklist.tickets SET title = 'title-changed' WHERE project_id = 'proj-a' AND id = 't-1';",
        ),
        (
            "dup-token-removed",
            "UPDATE checklist.tickets SET brief = 'brief-changed' WHERE project_id = 'proj-a' AND id = 't-1';",
        ),
        (
            "null-project-insert-and-updates",
            r#"INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details)
               VALUES ('wf-1', NULL, 'note', 1, 'open', '{"k":"v","shared":"s"}'::jsonb);
               UPDATE checklist.workflow_records SET revision = 2 WHERE id = 'wf-1';
               UPDATE checklist.workflow_records SET state = 'closed', details = '{"k":"v2","k2":"v3"}'::jsonb WHERE id = 'wf-1';"#,
        ),
        (
            "project-null-to-a",
            "UPDATE checklist.workflow_records SET project_id = 'proj-a' WHERE id = 'wf-1';",
        ),
        (
            "project-a-to-b",
            "UPDATE checklist.workflow_records SET project_id = 'proj-b' WHERE id = 'wf-1';",
        ),
        (
            "project-b-to-null",
            "UPDATE checklist.workflow_records SET project_id = NULL WHERE id = 'wf-1';",
        ),
    ];
    for (step, sql) in steps {
        run_both(before, after, step, sql).await;
    }
}

async fn exercise_payload_and_key_edges(before: &PgPool, after: &PgPool) {
    let steps = [
        (
            "oversized-transition",
            "UPDATE checklist.workflow_records SET details = jsonb_build_object('big', repeat('z', 2000100)) WHERE id = 'wf-1';",
        ),
        (
            "oversized-same-reason",
            "UPDATE checklist.workflow_records SET revision = 3 WHERE id = 'wf-1';",
        ),
        (
            "invalid-payload-reason-change",
            "INSERT INTO checklist.payloads (id, bytes, part_count, sha256)
             VALUES ('00000000-0000-4000-8000-000000000001', 10, 1, decode(repeat('00', 32), 'hex'));
             UPDATE checklist.workflow_records
             SET details = '{\"small\":\"ok\"}'::jsonb, payload_id = '00000000-0000-4000-8000-000000000001'
             WHERE id = 'wf-1';",
        ),
        (
            "valid-chunk-payload-recovery",
            r#"INSERT INTO checklist.payloads (id, bytes, part_count, sha256)
               VALUES ('00000000-0000-4000-8000-000000000002', 39, 1, sha256('{"chunk_k":"chunk_v","extra":"tok-c"}'::bytea));
               INSERT INTO checklist.payload_parts (payload_id, ordinal, data)
               VALUES ('00000000-0000-4000-8000-000000000002', 0, '{"chunk_k":"chunk_v","extra":"tok-c"}'::bytea);
               UPDATE checklist.workflow_records SET payload_id = '00000000-0000-4000-8000-000000000002' WHERE id = 'wf-1';"#,
        ),
        (
            "source-id-change-and-empty-direct",
            r#"INSERT INTO checklist.epics (project_id, id, key, revision, name)
               VALUES ('proj-a', 'epic-move-1', 'PA-E2', 1, 'Movable');
               UPDATE checklist.epics SET id = 'epic-move-2' WHERE project_id = 'proj-a' AND id = 'epic-move-1';
               SELECT checklist.index_epic_reference_source('record', 'direct-empty', 'proj-a', '{"a":"b"}'::jsonb);
               SELECT checklist.index_epic_reference_source('record', 'direct-empty', 'proj-a', '{}'::jsonb);
               DELETE FROM checklist.workflow_records WHERE id = 'wf-1';"#,
        ),
    ];
    for (step, sql) in steps {
        run_both(before, after, step, sql).await;
    }
}

async fn exercise_retired_targets_and_deletes(before: &PgPool, after: &PgPool) {
    run_both(
        before,
        after,
        "epic-deleted-event",
        r#"INSERT INTO checklist.retired_epic_targets (target) VALUES ('retired-target-xyz');
           INSERT INTO checklist.event_ids (id, seq, occurred_at) VALUES ('ev-1', 1, '2026-12-14T06:00:00Z');
           INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload)
           VALUES (1, '2026-12-14T06:00:00Z', 'ev-1', 'proj-a', 'proj-a', 'owner', 'epic_deleted', 'owner',
                   '{"deleted":true,"epic_id":"retired-target-xyz","extra":"ok"}'::jsonb);"#,
    )
    .await;
    let tok_sql = "UPDATE checklist.tickets SET title = 'retired-target-xyz' WHERE project_id = 'proj-a' AND id = 't-1'";
    let big_sql = "UPDATE checklist.tickets SET brief = repeat('q', 2000100) WHERE project_id = 'proj-a' AND id = 't-1'";
    for pool in [before, after] {
        assert_23503(pool, tok_sql, "retired token on update").await;
        assert_23503(pool, big_sql, "oversized update with retired target").await;
    }
    run_both(
        before,
        after,
        "delete-attempt-and-ticket",
        "DELETE FROM checklist.retired_epic_targets WHERE target = 'retired-target-xyz';
         DELETE FROM checklist.attempts WHERE project_id = 'proj-a' AND id = 'att-1';
         DELETE FROM checklist.tickets WHERE project_id = 'proj-a' AND id = 't-1';",
    )
    .await;
}

async fn open_seeded_pair() -> (PgPool, PgPool) {
    let before = open_db_at(Some(70217)).await;
    let after = open_db_at(None).await;
    seed_workload(&before).await;
    seed_workload(&after).await;
    (before, after)
}

async fn verify_forward_upgrade(before: &PgPool, after: &PgPool) {
    migrate_to(before, 70257).await;
    let applied: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM public._sqlx_migrations WHERE version = 70218 AND success)",
    )
    .fetch_one(before)
    .await
    .unwrap();
    assert!(applied, "migration 070218 must be recorded");
    run_both(
        before,
        after,
        "post-upgrade-project-update",
        "UPDATE checklist.projects SET name = 'Project Alpha Upgraded' WHERE id = 'proj-a';",
    )
    .await;
}

pub(crate) async fn parity_and_edge_cases() {
    let (before, after) = open_seeded_pair().await;
    assert_parity(&before, &after, "after-seed").await;
    run_ticket_and_checkpoint_updates(&before).await;
    run_ticket_and_checkpoint_updates(&after).await;
    assert_parity(&before, &after, "after-ticket-and-checkpoint-updates").await;
    exercise_project_and_duplicate_edges(&before, &after).await;
    exercise_payload_and_key_edges(&before, &after).await;
    exercise_retired_targets_and_deletes(&before, &after).await;
    verify_forward_upgrade(&before, &after).await;
    verify_recovery_role_grants(&after).await;
}

async fn verify_recovery_role_grants(pool: &PgPool) {
    let role = format!("cl670_rec_{}", Uuid::new_v4().simple());
    exec(
        pool,
        &format!(
            "CREATE ROLE {role} LOGIN;
             GRANT USAGE ON SCHEMA checklist TO {role};
             GRANT SELECT ON ALL TABLES IN SCHEMA checklist TO {role};
             GRANT INSERT, DELETE ON checklist.epic_unproven_sources TO {role};
             GRANT INSERT, UPDATE, DELETE ON checklist.epic_ref_targets, checklist.epic_ref_shapes,
                 checklist.epic_ref_shape_keys, checklist.epic_ref_sources, checklist.epic_ref_edges TO {role};
             GRANT UPDATE (singleton) ON checklist.epic_reference_fence TO {role};
             GRANT INSERT, UPDATE, DELETE ON checklist.workflow_records TO {role};
             SET LOCAL ROLE {role};
             INSERT INTO checklist.workflow_records (id, project_id, family, revision, details)
             VALUES ('rec-1', 'proj-a', 'note', 1, '{{\"s\":\"initial\"}}'::jsonb);
             UPDATE checklist.workflow_records SET details = '{{\"s\":\"updated\"}}'::jsonb WHERE id = 'rec-1';
             UPDATE checklist.workflow_records SET details = jsonb_build_object('big', repeat('r', 2000100)) WHERE id = 'rec-1';
             UPDATE checklist.workflow_records SET details = '{{}}'::jsonb, payload_id = '00000000-0000-4000-8000-000000000001' WHERE id = 'rec-1';
             UPDATE checklist.workflow_records SET payload_id = NULL, details = '{{\"s\":\"normal\"}}'::jsonb WHERE id = 'rec-1';
             DELETE FROM checklist.workflow_records WHERE id = 'rec-1';"
        ),
    )
    .await;
}

async fn measure_update_churn(pool: &PgPool) -> (i64, i64) {
    let (ins_0, del_0) = incoming_stats(pool).await;
    run_ticket_and_checkpoint_updates(pool).await;
    let (ins_1, del_1) = incoming_stats(pool).await;
    (ins_1 - ins_0, del_1 - del_0)
}

fn assert_churn_reduction(before: (i64, i64), after: (i64, i64)) {
    let (b_ins, b_del) = before;
    let (a_ins, a_del) = after;
    println!(
        "CL-670 epic_incoming_refs 50-update churn: before=(ins={b_ins}, del={b_del}) after=(ins={a_ins}, del={a_del})"
    );
    assert!(
        b_ins > 2000 && b_del > 2000,
        "low baseline: {b_ins}/{b_del}"
    );
    assert!(a_ins * 20 < b_ins, "ins reduction: {b_ins} -> {a_ins}");
    assert!(a_del * 20 < b_del, "del reduction: {b_del} -> {a_del}");
}

async fn verify_noop_and_delete_churn(before: &PgPool, after: &PgPool) {
    let (ins_0, del_0) = incoming_stats(after).await;
    let noop_sql =
        "UPDATE checklist.projects SET next_ticket_number = next_ticket_number + 1 WHERE id = 'proj-a';
         UPDATE checklist.tickets SET revision = revision + 1, sort_order = 999 WHERE project_id = 'proj-a' AND id = 't-1';
         UPDATE checklist.tickets SET title = title WHERE project_id = 'proj-a' AND id = 't-1';";
    run_both(before, after, "churn-after-noop", noop_sql).await;
    let (ins_1, del_1) = incoming_stats(after).await;
    assert_eq!((ins_1 - ins_0, del_1 - del_0), (0, 0), "no-op churn");
    run_both(
        before,
        after,
        "churn-after-deletes",
        "DELETE FROM checklist.attempts WHERE project_id = 'proj-a' AND id = 'att-1';
         DELETE FROM checklist.tickets WHERE project_id = 'proj-a' AND id = 't-1';",
    )
    .await;
}

pub(crate) async fn reduces_update_churn() {
    let (before, after) = open_seeded_pair().await;
    let before_churn = measure_update_churn(&before).await;
    let after_churn = measure_update_churn(&after).await;
    assert_parity(&before, &after, "churn-after-updates").await;
    assert_churn_reduction(before_churn, after_churn);
    verify_noop_and_delete_churn(&before, &after).await;
}
