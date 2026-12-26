use super::identity_fixture::{Fixture, OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_store_retention::retention_records::save_closed_policy;
use ring::digest::{SHA256, digest};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

pub(crate) const SWEEP_ID: &str = "ticket-retention-sweep";
pub(crate) const AGED_HOURS: i32 = 10 * 24;

pub(crate) async fn init_purge_fixture() -> Fixture {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    let projects = [PROJECT, OTHER_PROJECT];
    sqlx::query(
        "INSERT INTO checklist.project_work_fences(project_id)
         SELECT p FROM unnest($1::text[]) AS p",
    )
    .bind(&projects[..])
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         SELECT p,'epic-cl888','EP-888',1,'CL-888 fixture' FROM unnest($1::text[]) AS p",
    )
    .bind(&projects[..])
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
         SELECT p,s.id,s.name,s.cat,1,s.ord
         FROM unnest($1::text[]) AS p
         CROSS JOIN (VALUES ('st-open','Open','queued',1),('st-done','Done','done',2))
           AS s(id,name,cat,ord)",
    )
    .bind(&projects[..])
    .execute(&fixture.pool)
    .await
    .unwrap();
    let mut tx = fixture.pool.begin().await.unwrap();
    save_closed_policy(
        &mut tx,
        PROJECT,
        ClosedPolicy {
            closed_days: 3,
            closed_purge_enabled: true,
            done_evidence_enabled: false,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    fixture
}

pub(crate) async fn seed_ticket_at(
    pool: &PgPool,
    project: &str,
    id: &str,
    key: &str,
    status: &str,
    age_hours: i32,
) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
             created_at,updated_at,closed_at,close_activity_at)
         SELECT $1,$2,$3,1,'epic-cl888',$4,'CL-888 ticket','ready',at,at,
                CASE WHEN $4='st-done' THEN at END,CASE WHEN $4='st-done' THEN at END
         FROM (SELECT clock_timestamp() - ($5::int * interval '1 hour') AS at) ts",
    )
    .bind(project)
    .bind(id)
    .bind(key)
    .bind(status)
    .bind(age_hours)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_note(
    pool: &PgPool,
    project: &str,
    note_id: &str,
    task_id: &str,
    body: &str,
    age_hours: i32,
) {
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,
             kind,effective_audience,body,created_at)
         VALUES ($1,$2,1,$3,'fixture','system','historical','note','all',$4,
                 clock_timestamp() - ($5::int * interval '1 hour'))",
    )
    .bind(project)
    .bind(note_id)
    .bind(task_id)
    .bind(body)
    .bind(age_hours)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn insert_payload(pool: &PgPool, bytes: &[u8]) -> Uuid {
    const PART_SIZE: usize = 262_144;
    let id = Uuid::new_v4();
    let sha = digest(&SHA256, bytes);
    let chunks: Vec<&[u8]> = if bytes.is_empty() {
        vec![&[]]
    } else {
        bytes.chunks(PART_SIZE).collect()
    };
    sqlx::query("INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(bytes.len() as i64)
        .bind(sha.as_ref())
        .bind(chunks.len() as i32)
        .execute(pool)
        .await
        .unwrap();
    for (ordinal, chunk) in chunks.into_iter().enumerate() {
        sqlx::query(
            "INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES ($1,$2,$3)",
        )
        .bind(id)
        .bind(ordinal as i32)
        .bind(chunk)
        .execute(pool)
        .await
        .unwrap();
    }
    id
}

pub(crate) async fn insert_corrupt_payload(pool: &PgPool, mode: &str) -> Uuid {
    let id = Uuid::new_v4();
    let raw = match mode {
        "invalid_json" => b"{not valid json".as_slice(),
        _ => b"{\"ok\":true}".as_slice(),
    };
    let mut sha = digest(&SHA256, raw).as_ref().to_vec();
    if mode == "bad_sha" {
        sha[0] ^= 0xff;
    }
    let part_count = if mode == "missing_part" { 2 } else { 1 };
    sqlx::query("INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(raw.len() as i64)
        .bind(&sha)
        .bind(part_count)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.payload_parts(payload_id,ordinal,data) VALUES ($1,0,$2)")
        .bind(id)
        .bind(raw)
        .execute(pool)
        .await
        .unwrap();
    id
}

pub(crate) struct CommandSeed<'a> {
    pub(crate) id: &'a str,
    pub(crate) project: Option<&'a str>,
    pub(crate) method: &'a str,
    pub(crate) receipt_kind: &'a str,
    pub(crate) state: &'a str,
    pub(crate) result: Option<Value>,
    pub(crate) payload: Option<Uuid>,
    pub(crate) protected: bool,
    pub(crate) digest: &'a str,
}

pub(crate) async fn insert_command(pool: &PgPool, seed: CommandSeed<'_>) {
    let committed = seed.receipt_kind == "command" && seed.state == "succeeded";
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,legacy_digest,
             state,result,payload_id,receipt_kind,semantic_committed,protected_refcount)
         VALUES ($1,$2,$3,$4,sha256(convert_to($5,'UTF8')),$5,$6,$7,$8,$9,$10,$11::int)",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(seed.id)
    .bind(seed.project)
    .bind(seed.method)
    .bind(seed.digest)
    .bind(seed.state)
    .bind(seed.result)
    .bind(seed.payload)
    .bind(seed.receipt_kind)
    .bind(committed)
    .bind(seed.protected)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn insert_event(
    pool: &PgPool,
    project: &str,
    entity: Option<&str>,
    payload: Value,
) {
    sqlx::query(
        "WITH clock AS (
            UPDATE checklist.installation SET event_head=event_head+1
            RETURNING event_head,statement_timestamp()-interval '240 hours' AS at
         ), keys AS (
            INSERT INTO checklist.event_ids(id,seq,occurred_at)
            SELECT $1,event_head,at FROM clock RETURNING *
         )
         INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,
             entity_kind,visibility,payload)
         SELECT id,seq,occurred_at,$2,$3,'fixture','fixture_event','task','project',$4 FROM keys",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(project)
    .bind(entity)
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_sweep_at_project(pool: &PgPool, project: &str) {
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,created_at,details)
         VALUES ($1,$1,1,clock_timestamp(),
                 jsonb_build_object('project',$2,'ticket',NULL,'preview',NULL,'tickets_complete',false))
         ON CONFLICT (id) DO UPDATE SET revision=internal_receipts.revision+1, details=EXCLUDED.details",
    )
    .bind(SWEEP_ID)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn read_sweep(pool: &PgPool) -> Value {
    sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.internal_receipts WHERE id=$1 AND family=$1",
    )
    .bind(SWEEP_ID)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(crate) async fn cancel_waiting_query(
    pool: &PgPool,
    blocker: Transaction<'static, Postgres>,
    pattern: &str,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut hit = false;
    while tokio::time::Instant::now() < deadline {
        let ok: Vec<bool> = sqlx::query_scalar(
            "SELECT pg_cancel_backend(pid) FROM pg_stat_activity
             WHERE datname=current_database() AND pid<>pg_backend_pid()
               AND state='active' AND wait_event_type='Lock' AND query LIKE $1",
        )
        .bind(pattern)
        .fetch_all(pool)
        .await
        .unwrap();
        if ok.into_iter().any(|b| b) {
            hit = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    assert!(hit, "timed out waiting for lock-blocked query {pattern}");
    while tokio::time::Instant::now() < deadline {
        let active: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname=current_database() AND pid<>pg_backend_pid()
               AND state='active' AND query LIKE $1",
        )
        .bind(pattern)
        .fetch_one(pool)
        .await
        .unwrap();
        if active == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    blocker.rollback().await.unwrap();
}

pub(crate) async fn wait_for_lock_query(pool: &PgPool, pattern: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity
             WHERE datname=current_database() AND pid<>pg_backend_pid()
               AND wait_event_type='Lock' AND query LIKE $1 LIMIT 1",
        )
        .bind(pattern)
        .fetch_optional(pool)
        .await
        .unwrap();
        if found.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for locked query {pattern}");
}
