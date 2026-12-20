//! CL-690: event fences probe `events_kind_scope_idx` or
//! `events_scope_newest_idx` and never walk NULL-kind (Swift-era) history. The production statements are included
//! byte for byte; the pre-CL-690 statements are the result oracle and show
//! that the buffer budget rejects the old scan.
use crate::identity_fixture::{create_disposable_database, disposable_endpoint};
use sqlx::{AssertSqlSafe, Connection, PgConnection};

const FENCE: &str =
    include_str!("../../../checklist-store-project-access/src/browser/rich/fence.sql");
const TICKET_HEAD: &str =
    include_str!("../../../checklist-store-project-access/src/browser/ticket_head.sql");
const RECEIVED: &str = include_str!(
    "../../../checklist-store-communication-service/src/communication/reads/received_fence.sql"
);
const CAPTURE: &str = include_str!(
    "../../../checklist-store-project-service/src/projects/ticket_page/capture_fence.sql"
);
const OLD_FENCE: &str = "SELECT COALESCE((SELECT max(seq) FROM checklist.events
    WHERE project_id=ANY($1::text[]) AND entity_kind=ANY($2::text[])
      AND (visibility='project' OR ($3 AND visibility='owner'))),0)";
const OLD_HEAD: &str = "SELECT COALESCE((SELECT seq FROM checklist.events WHERE project_id=$1
    AND visibility='project' AND entity_kind IN ('task','status','project') ORDER BY seq DESC LIMIT 1),0)";
const OLD_RECEIVED: &str = "SELECT COALESCE(MAX(seq),0) FROM checklist.events
    WHERE project_id::text=ANY($1) AND (entity_kind IN ('message','delivery','session','task','status','attempt')
      OR kind='message_delivery_updated')";
const OLD_CAPTURE: &str = "SELECT GREATEST(
    COALESCE((SELECT max(seq) FROM unnest($1::text[]) AS coverage(id)
      CROSS JOIN LATERAL (SELECT seq FROM checklist.events WHERE project_id=coverage.id ORDER BY seq DESC LIMIT 1) e),0),
    COALESCE((SELECT seq FROM checklist.events WHERE project_id IS NULL ORDER BY seq DESC LIMIT 1),0))";
/// Rows a generic plan may read in its event scans (rows returned plus rows
/// filtered, over all loops). A probe returns at most one row per partition;
/// the old fence reads every NULL-kind row, or with the index every typed row.
const ROW_BUDGET: i64 = 200;
const PROJECT_SETS: [&[&str]; 6] = [
    &["p1", "p2", "p3", "p4"],
    &["p1"],
    &["p2"],
    &["p3"],
    &["p4"],
    &[],
];
const KIND_SETS: [&[&str]; 5] = [
    &[
        "task", "ticket", "project", "tag", "status", "epic", "triage", "group", "message",
    ],
    &["task", "ticket", "message", "delivery"],
    &[
        "task",
        "ticket",
        "request",
        "human_request",
        "media_item",
        "media_round",
    ],
    &["task", "ticket", "attempt"],
    &[],
];

const SEED: &str = "
SET session_replication_role = replica;
SET TimeZone = 'UTC';
INSERT INTO checklist.installation (server_id, incarnation, admission_mode)
VALUES (gen_random_uuid(), gen_random_uuid(), 'writable');
INSERT INTO checklist.projects (id, revision, name, key_prefix, agent_rule_changes, policy_revision,
    taxonomy_revision, settings_revision, context_revision, closed_days, next_ticket_number,
    next_epic_number, next_triage_number)
SELECT 'p' || n, 1, 'Project ' || n, 'P' || n, 'allowed', 1, 1, 1, 1, 30, 1, 1, 1
FROM generate_series(1, 4) n;
SELECT checklist.maintain_event_partition(m::date, true) FROM (VALUES ('2026-10-01'), ('2026-12-01')) v(m);
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, entity_kind,
    entity_revision, visibility, visibility_key, owner_proof_id, payload)
SELECT n, '2026-10-01'::timestamptz + n * interval '1 minute', 'null-' || n,
    CASE WHEN n % 10 <> 0 THEN 'p' || (1 + n % 3) END,
    'e' || (n % 500), 'system', 'swift_import', NULL, NULL, 'project', NULL, NULL,
    jsonb_build_object('reason', repeat('x', 200))
FROM generate_series(1, 30000) n;
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, entity_kind,
    entity_revision, visibility, visibility_key, owner_proof_id, payload)
SELECT 30000 + n, '2026-12-01'::timestamptz + n * interval '1 second', 'bulk-' || n, 'p' || (1 + n % 2),
    'e' || (n % 500), 'system', 'bulk_changed', (ARRAY['task','delivery','message','group'])[1 + n % 4],
    1, 'project', NULL, NULL, '{}'
FROM generate_series(1, 40000) n;
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, entity_kind,
    entity_revision, visibility, visibility_key, owner_proof_id, payload)
SELECT 70000 + ord, occurred::timestamptz, 'typed-' || ord, project, 'typed-' || ord, 'system',
    COALESCE(kind, 'late_import') || '_changed', kind, 1, visibility, NULL, NULL, '{}'
FROM (VALUES (1, '2026-10-29', 'p2', 'attempt', 'project'), (2, '2026-12-02', 'p1', 'task', 'project'),
    (3, '2026-12-03', 'p2', 'delivery', 'project'), (4, '2026-12-04', 'p2', 'group', 'project'),
    (5, '2026-12-05', 'p2', 'session', 'owner'), (6, '2026-12-06', 'p1', 'attempt', 'project'),
    (7, '2026-12-07', 'p1', 'request', 'owner'), (8, '2026-12-08', NULL, 'browser_reader', 'owner'),
    (9, '2026-12-09', 'p1', 'message', 'owner'), (10, '2026-12-10', 'p1', NULL, 'project'))
    AS t(ord, occurred, project, kind, visibility);
UPDATE checklist.installation SET event_head = 70010;
RESET session_replication_role;
ANALYZE checklist.events;
CREATE FUNCTION pg_temp.plan_cost(statement text, OUT buffers bigint, OUT examined bigint)
LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || statement INTO plan;
    buffers := (plan->0->'Plan'->>'Shared Hit Blocks')::bigint
        + (plan->0->'Plan'->>'Shared Read Blocks')::bigint;
    SELECT COALESCE(sum(((n->>'Actual Rows')::numeric
            + COALESCE((n->>'Rows Removed by Filter')::numeric, 0)) * (n->>'Actual Loops')::numeric), 0)
        INTO examined
    FROM jsonb_path_query(plan, 'strict $.** ? (@.\"Node Type\" like_regex \"Scan$\"
        && @.\"Node Type\" != \"Function Scan\")') n;
END $$;
CREATE FUNCTION pg_temp.plan_json(statement text) RETURNS jsonb
LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || statement INTO plan;
    RETURN plan;
END $$;
SET plan_cache_mode = force_generic_plan;";

async fn open_seeded() -> PgConnection {
    let endpoint = disposable_endpoint();
    let database = create_disposable_database(&endpoint).await;
    let mut db = PgConnection::connect_with(&endpoint.database(&database))
        .await
        .expect("connect disposable event-fence database");
    let mut migrator = sqlx::migrate!("../checklist-store-core/migrations");
    migrator.dangerous_set_table_name("public._sqlx_migrations");
    migrator
        .run_direct(Some(70222), &mut db, false)
        .await
        .expect("migrate through 070222");
    exec(&mut db, SEED).await;
    // Migrate through 070257 (last pre-Phase-C migration; 070258 refuses populated stores without
    // an L0 retirement receipt).
    migrator
        .run_direct(Some(70257), &mut db, false)
        .await
        .expect("migrate through 070228 backfill");
    exec(&mut db, "ANALYZE checklist.event_fence_counters;").await;
    exec(
        &mut db,
        &format!(
            "PREPARE new_fence(text[],text[],boolean,text[],text) AS {FENCE};
             PREPARE old_fence(text[],text[],boolean) AS {OLD_FENCE};
             PREPARE new_head(text) AS {TICKET_HEAD};
             PREPARE new_received(text[]) AS {RECEIVED};
             PREPARE new_capture(text[]) AS {CAPTURE};"
        ),
    )
    .await;
    db
}

async fn exec(db: &mut PgConnection, sql: &str) {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(db)
        .await
        .unwrap_or_else(|err| panic!("SQL failed: {err}\n{sql}"));
}

async fn plan_cost(db: &mut PgConnection, statement: &str) -> (i64, i64) {
    sqlx::query_as("SELECT buffers, examined FROM pg_temp.plan_cost($1)")
        .bind(statement)
        .fetch_one(db)
        .await
        .unwrap_or_else(|err| panic!("EXPLAIN failed: {err}\n{statement}"))
}

async fn fence(
    db: &mut PgConnection,
    projects: &[&str],
    kinds: &[&str],
    owner: bool,
) -> (i64, i64) {
    let (new, _, _, _, _, _): (i64, i64, i64, i64, i64, String) = sqlx::query_as(FENCE)
        .bind(projects)
        .bind(kinds)
        .bind(owner)
        .bind(Vec::<&str>::new())
        .bind(None::<String>)
        .fetch_one(&mut *db)
        .await
        .expect("new fence");
    let old: i64 = sqlx::query_scalar(OLD_FENCE)
        .bind(projects)
        .bind(kinds)
        .bind(owner)
        .fetch_one(&mut *db)
        .await
        .expect("old fence");
    (new, old)
}

async fn received(db: &mut PgConnection, projects: &[&str]) -> (i64, i64) {
    let new: i64 = sqlx::query_scalar(RECEIVED)
        .bind(projects)
        .fetch_one(&mut *db)
        .await
        .expect("new received fence");
    let old: i64 = sqlx::query_scalar(OLD_RECEIVED)
        .bind(projects)
        .fetch_one(&mut *db)
        .await
        .expect("old received fence");
    (new, old)
}

async fn ticket_head(db: &mut PgConnection, project: &str) -> (i64, i64) {
    let (new, _, _, _, _): (i64, i64, i64, i64, i64) = sqlx::query_as(TICKET_HEAD)
        .bind(project)
        .fetch_one(&mut *db)
        .await
        .expect("new ticket head");
    let old: i64 = sqlx::query_scalar(OLD_HEAD)
        .bind(project)
        .fetch_one(&mut *db)
        .await
        .expect("old ticket head");
    (new, old)
}

async fn capture(db: &mut PgConnection, projects: &[&str]) -> (i64, i64) {
    let (new, _, _, _, _, _): (i64, i64, i64, i64, String, String) = sqlx::query_as(CAPTURE)
        .bind(projects)
        .fetch_one(&mut *db)
        .await
        .expect("new capture fence");
    let old: i64 = sqlx::query_scalar(OLD_CAPTURE)
        .bind(projects)
        .fetch_one(&mut *db)
        .await
        .expect("old capture fence");
    (new, old)
}

/// A PostgreSQL array literal for the prepared-statement probes.
fn array(items: &[&str]) -> String {
    format!("{{{}}}", items.join(","))
}

/// The old fence over the reader's projects, as a prepared generic plan.
fn old_scan() -> String {
    format!(
        "EXECUTE old_fence('{}','{}',false)",
        array(PROJECT_SETS[0]),
        array(KIND_SETS[0])
    )
}

type Scope = (&'static [&'static str], &'static [&'static str], bool);

/// Every (project set, kind set, owner visibility) fence scope under test.
fn scopes() -> Vec<Scope> {
    let mut all = Vec::new();
    for projects in PROJECT_SETS {
        for kinds in KIND_SETS {
            all.extend([(projects, kinds, false), (projects, kinds, true)]);
        }
    }
    all
}

async fn assert_equal_results(db: &mut PgConnection) {
    for (projects, kinds, owner) in scopes() {
        let (new, old) = fence(db, projects, kinds, owner).await;
        assert_eq!(new, old, "fence {projects:?} {kinds:?} owner={owner}");
    }
    for projects in PROJECT_SETS {
        let (new, old) = received(db, projects).await;
        assert_eq!(new, old, "received fence {projects:?}");
        let (new, old) = capture(db, projects).await;
        assert_eq!(new, old, "capture fence {projects:?}");
    }
    for project in ["p1", "p2", "p3", "p4", "missing"] {
        let (new, old) = ticket_head(db, project).await;
        assert_eq!(new, old, "ticket head {project}");
    }
}

/// The budget rejects the old statement with the new index (it reads every
/// typed row) and on the old schema (it walks the NULL-kind history).
async fn assert_budget_rejects_old_scan(db: &mut PgConnection) {
    let (buffers, examined) = plan_cost(db, &old_scan()).await;
    assert!(
        examined > ROW_BUDGET,
        "old fence with the index: {buffers} buffers, {examined} rows"
    );
    exec(db, "BEGIN; DROP INDEX checklist.events_kind_scope_idx;").await;
    let (buffers, examined) = plan_cost(db, &old_scan()).await;
    exec(db, "ROLLBACK").await;
    assert!(
        examined >= 30_000,
        "old fence without the index: {buffers} buffers, {examined} rows"
    );
}

async fn assert_probes_within_budget(db: &mut PgConnection) {
    let mut probes = vec![
        "EXECUTE new_head('p1')".to_owned(),
        "EXECUTE new_head('p3')".to_owned(),
    ];
    for projects in PROJECT_SETS {
        probes.push(format!("EXECUTE new_received('{}')", array(projects)));
        probes.push(format!("EXECUTE new_capture('{}')", array(projects)));
    }
    for (projects, kinds, owner) in scopes() {
        probes.push(format!(
            "EXECUTE new_fence('{}','{}',{owner},'{{}}',NULL)",
            array(projects),
            array(kinds)
        ));
    }
    for statement in probes {
        let (buffers, examined) = plan_cost(db, &statement).await;
        assert!(
            examined <= ROW_BUDGET,
            "{statement}: {buffers} buffers, {examined} rows"
        );
    }
    assert_counter_fences_skip_events(db).await;
}

async fn assert_counter_fences_skip_events(db: &mut PgConnection) {
    let counter_probes = [
        "EXECUTE new_head('p1')".to_owned(),
        "EXECUTE new_head('p3')".to_owned(),
        format!("EXECUTE new_received('{}')", array(PROJECT_SETS[0])),
        format!("EXECUTE new_capture('{}')", array(PROJECT_SETS[0])),
        format!(
            "EXECUTE new_fence('{}','{}',false,'{{}}',NULL)",
            array(PROJECT_SETS[0]),
            array(KIND_SETS[0])
        ),
    ];
    for statement in counter_probes {
        let plan: serde_json::Value = sqlx::query_scalar("SELECT pg_temp.plan_json($1)")
            .bind(&statement)
            .fetch_one(&mut *db)
            .await
            .expect("plan json");
        let text = plan.to_string();
        assert!(
            !text.contains("\"events_"),
            "{statement} must read event_fence_counters without scanning events partitions: {text}"
        );
    }
}

/// Results equal the pre-CL-690 statements for every scope, and each generic
/// plan stays within a row budget that the old statement exceeds.
pub(crate) async fn skip_null_kind_history() {
    let mut db = open_seeded().await;
    assert_equal_results(&mut db).await;
    assert_budget_rejects_old_scan(&mut db).await;
    assert_probes_within_budget(&mut db).await;
}
