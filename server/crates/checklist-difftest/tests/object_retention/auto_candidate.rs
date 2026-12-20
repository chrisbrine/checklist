//! CL-772 and CL-778: the automatic clear candidate (checklist-store-operations
//! maintenance) computes `clear_object_reason_v2` set-based. It must pick exactly
//! the ticket the per-object reference statement picks, including a purged ticket
//! with NULL status when `closed_at IS NOT NULL` (matching `schedule.sql` and
//! `trash/journal.rs`).
use super::*;

/// Per-object reference statement calling `clear_object_reason_v2` per object,
/// aligned with `schedule.sql` (`LEFT JOIN checklist.statuses`) per CL-778.
const PER_OBJECT: &str = "SELECT t.project_id::text,t.id::text,statement_timestamp()
     FROM checklist.tickets t LEFT JOIN checklist.statuses s
       ON (s.project_id,s.id)=(t.project_id,t.status_id)
     JOIN checklist.projects p ON p.id=t.project_id AND NOT p.archived
     WHERE ($1::text IS NULL OR (t.project_id,t.id)>($1,$2)) AND t.closed_at IS NOT NULL
       AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))
       AND EXISTS(SELECT FROM checklist.objects o WHERE (o.project_id,o.ticket_id)=(t.project_id,t.id)
            AND o.bucket_role='managed' AND o.state='available' AND o.retain_until<=statement_timestamp()
            AND checklist.clear_object_reason_v2(o,statement_timestamp()) IS NULL)
       AND NOT EXISTS(SELECT FROM checklist.storage_jobs j WHERE j.project_id=t.project_id
            AND j.state IN ('queued','running') AND (j.task_id=t.id
              OR (j.kind='object_clear_schedule' AND j.details->>'automatic_ticket_id'=t.id)))
     ORDER BY t.project_id,t.id LIMIT 1";
const SET_BASED: &str =
    include_str!("../../../checklist-store-operations/src/maintenance/clear_candidate.sql");
const HELD: usize = 5_000;

type Pick = Option<(String, String)>;

/// Each object alone decides its ticket: both statements agree, and the ticket is
/// picked exactly when the object has no reason (including a purged ticket with
/// NULL status when `closed_at IS NOT NULL`, matching schedules).
pub(super) async fn candidates(g: &Gear, phase: &str, reasons: Reasons) -> Vec<String> {
    let objects: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT display_name,id,ticket_id::text FROM checklist.objects
         WHERE project_id=$1 AND bucket_role='managed' ORDER BY display_name COLLATE \"C\"",
    )
    .bind(MIX)
    .fetch_all(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(objects.len(), OBJECTS);
    let mut problems = Vec::new();
    for ((name, id, ticket), (label_name, reason)) in objects.iter().zip(reasons) {
        let (set_based, per_object) = alone(g, *id).await;
        let expected = reason.is_none();
        let picked = set_based == Some((MIX.into(), ticket.clone()));
        if set_based != per_object || name != label_name || picked != expected {
            problems.push(format!(
                "{phase}: candidate {name} set-based {set_based:?}, per-object {per_object:?}, \
                 expected picked={expected}"
            ));
        }
    }
    problems
}

/// Both statements while every other available object of the mix waits in
/// trash_pending. The transaction rolls back.
async fn alone(g: &Gear, id: Uuid) -> (Pick, Pick) {
    let mut tx = g.f.pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE checklist.objects SET state='trash_pending'
         WHERE project_id=$1 AND id<>$2 AND bucket_role='managed' AND state='available'",
    )
    .bind(MIX)
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    let set_based = pick(&mut tx, SET_BASED, Some((MIX, ""))).await;
    let per_object = pick(&mut tx, PER_OBJECT, Some((MIX, ""))).await;
    tx.rollback().await.unwrap();
    (set_based, per_object)
}

/// One candidate statement under the retention lock, as the maintenance turn runs it.
async fn pick(db: &mut PgConnection, sql: &'static str, after: Option<(&str, &str)>) -> Pick {
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *db)
        .await
        .unwrap();
    let (project, ticket) = after.unzip();
    sqlx::query_as::<_, (String, String, OffsetDateTime)>(sql)
        .bind(project)
        .bind(ticket)
        .fetch_optional(db)
        .await
        .unwrap()
        .map(|(project, ticket, _)| (project, ticket))
}

/// A closed ticket with 5,000 held due objects, and one with 5,000 due objects
/// that pass every branch up to the missing backup proof, stay within the lane's
/// 5 s statement budget. Prints both plans and the per-object statement's time.
pub(crate) async fn held_candidates() {
    let g = Gear::new().await;
    for (name, held) in [("held", true), ("unbacked", false)] {
        seed_ticket(&g, name, held).await;
    }
    assert!(proved(&g).await, "every object must reach its own branches");
    let (set_based, plan) = timed(&g, SET_BASED, "5s").await;
    let (old, old_plan) = timed(&g, PER_OBJECT, "0").await;
    println!("CL-772 set-based candidate over 2 x {HELD} objects: {set_based:?}\n{plan}");
    println!("CL-761 per-object candidate over 2 x {HELD} objects: {old:?}\n{old_plan}");
}

async fn proved(g: &Gear) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.epic_reference_fence WHERE singleton AND index_ready)
                AND NOT EXISTS (SELECT FROM checklist.epic_unproven_sources)",
    )
    .fetch_one(&g.f.pool)
    .await
    .unwrap()
}

/// One run of `sql`, which must find no candidate, then its plan, under the
/// statement timeout `limit` ("5s" is the lane's; "0" is none) in a rolled-back
/// transaction.
async fn timed(g: &Gear, sql: &'static str, limit: &str) -> (Duration, String) {
    let mut tx = g.f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('statement_timeout',$1,true)")
        .bind(limit)
        .execute(&mut *tx)
        .await
        .unwrap();
    let started = Instant::now();
    assert_eq!(pick(&mut tx, sql, None).await, None);
    let elapsed = started.elapsed();
    let plan = explain(&mut tx, sql).await;
    tx.rollback().await.unwrap();
    (elapsed, plan)
}

async fn seed_ticket(g: &Gear, name: &str, held: bool) {
    ticket(&g.f.pool, name, 365).await;
    let seeded = sqlx::query(
        "WITH ids AS MATERIALIZED (SELECT gen_random_uuid() id FROM generate_series(1,$4::integer)),
         objects AS (
             INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,
                     bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             SELECT id,id,$1,$2,'attachment',1,1,$3,
                    'projects/'||$1||'/tickets/'||$2||'/attachment/'||id::text||'/v1/test',
                    'test',1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM ids
             RETURNING id)
         INSERT INTO checklist.storage_holds(id,object_id,revision,kind,state)
         SELECT 'held-'||id::text,id,1,'check','active' FROM objects WHERE $5",
    )
    .bind(PROJECT)
    .bind(name)
    .bind(g.managed.bucket())
    .bind(HELD as i32)
    .bind(held)
    .execute(&g.f.pool)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(seeded, if held { HELD as u64 } else { 0 });
}

async fn explain(db: &mut PgConnection, sql: &str) -> String {
    let lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, BUFFERS, SUMMARY ON) {sql}"
    )))
    .bind(None::<String>)
    .bind(None::<String>)
    .fetch_all(db)
    .await
    .unwrap();
    lines.join("\n")
}
