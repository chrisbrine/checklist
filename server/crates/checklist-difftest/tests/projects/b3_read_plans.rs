//! CL-691 batch B3 regression tests: live `event_fence_counters` maintenance and
//! generic-plan index usage across F4, F9, F12, F13, F14, F15 and F16.
use crate::identity_fixture::disposable_pool;
use checklist_store_events::{
    EventDraft, decrement_event_counts, finish_transaction, recount_event_fences,
};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool};
use uuid::Uuid;

const FENCE: &str =
    include_str!("../../../checklist-store-project-access/src/browser/rich/fence.sql");
const TICKET_HEAD: &str =
    include_str!("../../../checklist-store-project-access/src/browser/ticket_head.sql");
const RECEIVED: &str = include_str!(
    "../../../checklist-store-communication-service/src/communication/reads/received_fence.sql"
);
const STREAM_EVENTS: &str =
    include_str!("../../../checklist-store-activity-service/src/activity/stream_event_rows.sql");
const REQUEST_SEARCH: &str = concat!(
    include_str!("../../../checklist-store-owner-service/src/owner_inbox/workspace.sql"),
    include_str!("../../../checklist-store-owner-service/src/owner_inbox/request_search.sql")
);

type CounterRow = (String, String, i64, i64, i64, i64);

fn draft(project: Option<&str>, kind: &str, entity_kind: Option<&str>, vis: &str) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: project.map(str::to_owned),
        entity_id: Some("e1".into()),
        actor: "tester".into(),
        kind: kind.into(),
        entity_kind: entity_kind.map(str::to_owned),
        entity_revision: Some(1),
        visibility: vis.into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    }
}

async fn oracle_counters(pool: &PgPool) -> Vec<CounterRow> {
    sqlx::query_as(
        "SELECT project_id, family, max_seq, project_max_seq, owner_max_seq, event_count
         FROM (
             SELECT COALESCE(project_id, '') AS project_id, ''::text COLLATE \"C\" AS family,
                    max(seq) AS max_seq,
                    COALESCE(max(seq) FILTER (WHERE visibility='project'), 0) AS project_max_seq,
                    COALESCE(max(seq) FILTER (WHERE visibility IN ('project','owner')), 0) AS owner_max_seq,
                    count(*) AS event_count
             FROM checklist.events GROUP BY 1
             UNION ALL
             SELECT COALESCE(project_id, ''), entity_kind COLLATE \"C\", max(seq),
                    COALESCE(max(seq) FILTER (WHERE visibility='project'), 0),
                    COALESCE(max(seq) FILTER (WHERE visibility IN ('project','owner')), 0),
                    count(*)
             FROM checklist.events WHERE entity_kind IS NOT NULL AND entity_kind <> '' GROUP BY 1, 2
         ) q ORDER BY project_id, family",
    )
    .fetch_all(pool)
    .await
    .expect("oracle event fence counters")
}

async fn actual_counters(pool: &PgPool) -> Vec<CounterRow> {
    sqlx::query_as(
        "SELECT project_id, family, max_seq, project_max_seq, owner_max_seq, event_count
         FROM checklist.event_fence_counters ORDER BY project_id, family",
    )
    .fetch_all(pool)
    .await
    .expect("actual event fence counters")
}

async fn seed_base_store(pool: &PgPool) {
    let sql = "
        INSERT INTO checklist.installation (server_id, incarnation, admission_mode)
        VALUES (gen_random_uuid(), gen_random_uuid(), 'writable');
        INSERT INTO checklist.projects (id, revision, name, key_prefix, agent_rule_changes,
            policy_revision, taxonomy_revision, settings_revision, context_revision,
            closed_days, next_ticket_number, next_epic_number, next_triage_number)
        VALUES ('p1', 1, 'Project 1', 'P1', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1),
               ('p2', 1, 'Project 2', 'P2', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1);
        SELECT checklist.maintain_event_partition(date_trunc('month', now() AT TIME ZONE 'UTC')::date, true);
        SELECT checklist.maintain_event_partition(
            (date_trunc('month', now() AT TIME ZONE 'UTC') + interval '1 month')::date, true);
    ";
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .expect("seed base store");
}

async fn commit_batch(pool: &PgPool, drafts: Vec<EventDraft>) {
    let tx = pool.begin().await.expect("begin event batch");
    finish_transaction(tx, drafts, false)
        .await
        .expect("commit event batch");
    assert_eq!(actual_counters(pool).await, oracle_counters(pool).await);
}

async fn counter_summary(conn: &mut PgConnection, project: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT max_seq, event_count FROM checklist.event_fence_counters
         WHERE project_id=$1 AND family=''",
    )
    .bind(project)
    .fetch_one(conn)
    .await
    .expect("project all-family counter row")
}

pub(crate) async fn event_fence_counters_stay_exact() {
    let pool = disposable_pool("b3-counters").await;
    checklist_store_core::migrate(&pool)
        .await
        .expect("migrate latest");
    seed_base_store(&pool).await;

    commit_batch(
        &pool,
        vec![
            draft(Some("p1"), "task_created", Some("task"), "project"),
            draft(Some("p1"), "note_added", Some("message"), "owner"),
            draft(Some("p1"), "delivery_queued", Some("delivery"), "session"),
            draft(Some("p1"), "legacy_import", None, "project"),
            draft(None, "backup_created", Some("backup"), "owner"),
        ],
    )
    .await;
    commit_batch(
        &pool,
        vec![
            draft(Some("p1"), "task_updated", Some("task"), "owner"),
            draft(Some("p2"), "epic_created", Some("epic"), "project"),
        ],
    )
    .await;

    let mut conn = pool.acquire().await.expect("acquire");
    sqlx::query("DELETE FROM checklist.events WHERE project_id='p2' AND entity_kind='epic'")
        .execute(&mut *conn)
        .await
        .expect("delete p2 epic event");
    decrement_event_counts(&mut conn, "p2", &[Some("epic".into())])
        .await
        .expect("decrement event counts");
    assert_eq!(counter_summary(&mut conn, "p2").await, (7, 0));

    sqlx::query("DELETE FROM checklist.events WHERE project_id='p1' AND entity_kind IS NULL")
        .execute(&mut *conn)
        .await
        .expect("delete p1 null-kind event");
    recount_event_fences(&mut conn)
        .await
        .expect("recount event fences");
    assert_eq!(counter_summary(&mut conn, "p1").await, (6, 4));
}

async fn generic_plan(conn: &mut PgConnection, sql: &str) -> String {
    let plan: Value = sqlx::query_scalar("SELECT pg_temp.generic_plan($1)")
        .bind(sql)
        .fetch_one(conn)
        .await
        .unwrap_or_else(|err| panic!("GENERIC_PLAN failed: {err}\n{sql}"));
    plan.to_string()
}

const PLAN_CASES: [(&str, &str, &[&str], &[&str]); 10] = [
    (
        "F4 fence",
        FENCE,
        &["event_fence_counters_pk"],
        &["\"events_"],
    ),
    (
        "F4 ticket_head",
        TICKET_HEAD,
        &["event_fence_counters_pk"],
        &["\"events_"],
    ),
    (
        "F4 received",
        RECEIVED,
        &["event_fence_counters_pk"],
        &["\"events_"],
    ),
    (
        "F9 file_metadata",
        "SELECT 'object',id::text,jsonb_build_object('id',id)
         FROM checklist.objects WHERE project_id=$1::text AND id=ANY($2::text[]::uuid[]) AND bucket_role='managed'
         UNION ALL SELECT 'attachment',id::text,jsonb_build_object('id',id)
         FROM checklist.attachments WHERE project_id=$1::text AND id=ANY($3::text[]) AND NOT unlinked",
        &["(id = ANY (($2)::uuid[]))", "attachments_pkey"],
        &["Seq Scan"],
    ),
    (
        "F12 request_search",
        REQUEST_SEARCH,
        &["messages_human_request_idx"],
        &["\"Relation Name\":\"messages\",\"Alias\":\"m\",\"Node Type\":\"Seq Scan\""],
    ),
    (
        "F12 pickup",
        "SELECT id::text FROM checklist.messages
         WHERE project_id=$1::text AND pickup_pending ORDER BY storage_order LIMIT 51",
        &["messages_pickup_order_idx"],
        &["Seq Scan"],
    ),
    (
        "F12 delivery_omissions",
        "SELECT id::text FROM checklist.messages
         WHERE project_id=$1::text AND (details ? 'delivery_omissions') ORDER BY storage_order LIMIT 51",
        &["messages_delivery_omissions_idx"],
        &["Seq Scan"],
    ),
    (
        "F13 sessions_live_machine",
        "SELECT id::text FROM checklist.sessions WHERE machine_id=$1::text AND ended_at IS NULL",
        &["sessions_live_machine_idx"],
        &["Seq Scan"],
    ),
    (
        "F14 relations_union",
        "SELECT r.id::text FROM checklist.relations r WHERE r.project_id=$1::text AND r.source_task_id=$2::text
         UNION ALL
         SELECT r.id::text FROM checklist.relations r WHERE r.project_id=$1::text AND r.target_task_id=$2::text
           AND r.source_task_id IS DISTINCT FROM $2::text",
        &["relations_source_idx", "relations_target_idx"],
        &["Seq Scan"],
    ),
    (
        "F15 stream_event_rows",
        STREAM_EVENTS,
        &["event_ids_seq_key", "Nested Loop"],
        &["Merge Append", "Hash Join"],
    ),
];

pub(crate) async fn non_board_read_plans_use_indexes() {
    let pool = disposable_pool("b3-plans").await;
    checklist_store_core::migrate(&pool)
        .await
        .expect("migrate latest");
    seed_base_store(&pool).await;
    let mut conn = pool.acquire().await.expect("acquire");
    sqlx::raw_sql(
        "CREATE FUNCTION pg_temp.generic_plan(statement text) RETURNS jsonb
         LANGUAGE plpgsql AS $$
         DECLARE plan jsonb;
         BEGIN
             EXECUTE 'EXPLAIN (GENERIC_PLAN, FORMAT JSON) ' || statement INTO plan;
             RETURN plan;
         END $$;
         SET enable_seqscan = off;
         SET plan_cache_mode = force_generic_plan;",
    )
    .execute(&mut *conn)
    .await
    .expect("set planner options");

    for (label, sql, must_contain, must_omit) in PLAN_CASES {
        let plan = generic_plan(&mut conn, sql).await;
        for needle in must_contain {
            assert!(
                plan.contains(needle),
                "{label} plan missing {needle}: {plan}"
            );
        }
        for needle in must_omit {
            assert!(
                !plan.contains(needle),
                "{label} plan unexpectedly contained {needle}: {plan}"
            );
        }
    }
}
