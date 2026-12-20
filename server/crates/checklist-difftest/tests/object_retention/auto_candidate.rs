//! CL-772/CL-778: `clear_candidate.sql` must match per-object `clear_object_reason_v2`,
//! including purged tickets with NULL status and active `storage_jobs` suppression.
use super::*;

const PER_OBJECT: &str = "SELECT t.project_id::text,t.id::text,statement_timestamp()
 FROM checklist.tickets t LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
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

/// Each object alone decides its ticket; also pins active `storage_jobs` suppression.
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
        let (set_based, per_object) = alone(g, *id, None).await;
        let expected = reason.is_none();
        let picked = set_based == Some((MIX.into(), ticket.clone()));
        if set_based != per_object || name != label_name || picked != expected {
            problems.push(format!("{phase}: {name} {set_based:?}/{per_object:?}"));
        }
    }
    if phase == "proved" {
        let backed = objects.iter().find(|(n, _, _)| n == "backed").unwrap().1;
        problems.extend(job_suppression(g, backed).await);
    }
    problems
}

async fn job_suppression(g: &Gear, backed: Uuid) -> Vec<String> {
    let (del, sched) = ("ticket_object_delete", "object_clear_schedule");
    let auto = r#"{"automatic_ticket_id":"due"}"#;
    let mut problems = Vec::new();
    for (task, kind, state, details, active) in [
        (Some("due"), del, "queued", "{}", true),
        (Some("due"), del, "running", "{}", true),
        (None, sched, "queued", auto, true),
        (None, sched, "running", auto, true),
        (Some("due"), del, "completed", "{}", false),
        (None, sched, "completed", auto, false),
    ] {
        let want = (!active).then(|| (MIX.into(), "due".into()));
        let (set_based, per_object) = alone(g, backed, Some((task, kind, state, details))).await;
        if set_based != per_object || set_based != want {
            problems.push(format!(
                "job {kind}/{state}: {set_based:?}/{per_object:?} != {want:?}"
            ));
        }
    }
    problems
}

async fn alone(g: &Gear, id: Uuid, job: Option<(Option<&str>, &str, &str, &str)>) -> (Pick, Pick) {
    let mut tx = g.f.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.objects SET state='trash_pending' WHERE project_id=$1 AND id<>$2 AND bucket_role='managed' AND state='available'")
        .bind(MIX).bind(id).execute(&mut *tx).await.unwrap();
    if let Some((task, kind, state, details)) = job {
        sqlx::query("INSERT INTO checklist.storage_jobs(id,project_id,task_id,revision,kind,state,details) VALUES ('j-p',$1,$2,1,$3,$4,$5::jsonb)")
            .bind(MIX).bind(task).bind(kind).bind(state).bind(details).execute(&mut *tx).await.unwrap();
    }
    let set_based = pick(&mut tx, SET_BASED, Some((MIX, ""))).await;
    let per_object = pick(&mut tx, PER_OBJECT, Some((MIX, ""))).await;
    tx.rollback().await.unwrap();
    (set_based, per_object)
}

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

/// 2 x 5,000 due objects (held and unbacked) stay within the 5 s lane statement budget.
pub(crate) async fn held_candidates() {
    let g = Gear::new().await;
    for (name, held) in [("held", true), ("unbacked", false)] {
        seed_ticket(&g, name, held).await;
    }
    let proved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.epic_reference_fence WHERE singleton AND index_ready)
                AND NOT EXISTS (SELECT FROM checklist.epic_unproven_sources)",
    )
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert!(proved, "every object must reach its own branches");
    let (set_based, plan) = timed(&g, SET_BASED, "5s").await;
    let (old, old_plan) = timed(&g, PER_OBJECT, "0").await;
    println!("CL-772 set-based candidate over 2 x {HELD} objects: {set_based:?}\n{plan}");
    println!("CL-761 per-object candidate over 2 x {HELD} objects: {old:?}\n{old_plan}");
}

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
    let lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, BUFFERS, SUMMARY ON) {sql}"
    )))
    .bind(None::<String>)
    .bind(None::<String>)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    (elapsed, lines.join("\n"))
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
                    'test',1,sha256(convert_to('x','UTF8')),'available',now(),now() FROM ids RETURNING id)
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
