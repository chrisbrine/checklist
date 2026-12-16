//! The storage-job match of the retention reference proof probes the token
//! indexes of migration 070221 under the corpus fence, so it sees every job
//! written before the fence and reads only candidate documents (CL-696).

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::lock_starvation::{
    check_sql, init_fixture, insert_ticket, seed_bulk_storage_jobs,
    seed_done_tickets_and_shared_object, seed_managed_attachment,
};
use checklist_store_runtime::retention_records as store;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, Transaction};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(crate) const JOB_EDGES: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/job_edges.sql");
/// The match this replaced: the same walk over every retained document.
pub(crate) fn full_walk() -> String {
    let walk = JOB_EDGES
        .find(", hits AS (")
        .expect("job_edges.sql walks `hits`");
    format!(
        "{}{}",
        include_str!("job_edges_full_walk.sql"),
        &JOB_EDGES[walk..]
    )
}
/// Only the storage-job match probes the token indexes.
const MATCH_MARK: &str = "reference_tokens";

/// One time a retention statement waited for `storage_job_items`.
struct ItemsWait {
    fence_free: bool,
    query: String,
}

pub(crate) async fn storage_job_match_runs_under_the_corpus_fence() {
    let f = init_fixture().await;
    let att_id = seed_done_tickets_and_shared_object(&f).await;
    seed_bulk_storage_jobs(&f, att_id, 100).await;

    let turn = store::closed_turn(&f.store, PROJECT, "done-with-obj");
    let (turn, waits) = items_waits(&f.pool, turn).await;
    assert_eq!(turn.unwrap()["cause"], "done_evidence");
    assert_matches_under_fence(&waits, 0);

    // The page's check at a snapshot matches once without the fence, so a page
    // with nothing to retire never takes it. The retiring proof matches again
    // under the fence.
    let page = store::retire_cleanup_previews(&f.store, PROJECT, None);
    let (retired, waits) = items_waits(&f.pool, page).await;
    assert_eq!(retired.unwrap(), (1, Some("exp-unreferenced".into())));
    assert_matches_under_fence(&waits, 1);
    assert!(
        check_sql(
            &f,
            "SELECT EXISTS(SELECT FROM checklist.cleanup_previews WHERE id='exp-job-referenced')
                AND EXISTS(SELECT FROM checklist.storage_job_items i
                    JOIN checklist.storage_jobs j ON j.id=i.job_id
                    WHERE j.task_id='done-with-obj' AND j.cause='done_evidence'
                      AND i.reason='shared_reference')"
        )
        .await
    );
}

/// Every storage-job match reached the items under the corpus fence, except
/// `unfenced` snapshot checks before it, and at least one was fenced.
fn assert_matches_under_fence(waits: &[ItemsWait], unfenced: usize) {
    let matches: Vec<_> = waits
        .iter()
        .filter(|wait| wait.query.contains(MATCH_MARK))
        .collect();
    let free = matches.iter().filter(|wait| wait.fence_free).count();
    assert_eq!(free, unfenced, "storage-job matches without the fence");
    assert!(
        matches.len() > free,
        "no storage-job match ran under the fence"
    );
}

/// Run `op` while this session holds `storage_job_items` exclusively ahead of
/// each `op` transaction. Each time `op` waits for the table, record whether
/// another session can take the corpus fence, then let it through.
async fn items_waits<T>(pool: &PgPool, op: impl Future<Output = T>) -> (T, Vec<ItemsWait>) {
    let done = AtomicBool::new(false);
    let gate = lock_items(pool).await;
    let run = async {
        let output = op.await;
        done.store(true, Ordering::SeqCst);
        output
    };
    tokio::join!(run, watch_items(pool, &done, gate))
}

/// Record each wait for `storage_job_items` and let that transaction through,
/// until `done` is set and nothing waits.
async fn watch_items(
    pool: &PgPool,
    done: &AtomicBool,
    mut gate: Transaction<'static, Postgres>,
) -> Vec<ItemsWait> {
    let mut waits = Vec::new();
    loop {
        if let Some(query) = waiting_on_items(pool).await {
            let fence_free = fence_free(pool).await;
            waits.push(ItemsWait { fence_free, query });
            gate.commit().await.unwrap();
            // Granted when that transaction ends, ahead of the next one.
            gate = lock_items(pool).await;
            continue;
        }
        if done.load(Ordering::SeqCst) {
            gate.commit().await.unwrap();
            return waits;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

async fn lock_items(pool: &PgPool) -> Transaction<'static, Postgres> {
    let mut gate = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.storage_job_items IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    gate
}

async fn waiting_on_items(pool: &PgPool) -> Option<String> {
    sqlx::query_scalar(
        "SELECT a.query FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid
         WHERE l.locktype='relation' AND l.relation='checklist.storage_job_items'::regclass
           AND NOT l.granted AND a.datname=current_database()
         LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .unwrap()
}

pub(crate) async fn fence_free(pool: &PgPool) -> bool {
    let mut probe = pool.begin().await.unwrap();
    let free = sqlx::query(
        "SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE NOWAIT",
    )
    .execute(&mut *probe)
    .await
    .is_ok();
    probe.rollback().await.unwrap();
    free
}

pub(crate) async fn closed_turn_keeps_an_object_named_by_a_job_written_before_the_fence() {
    let f = init_fixture().await;
    seed_done_tickets_and_shared_object(&f).await;
    for (ticket, key, att_id) in [
        ("done-race", "RT-13", "race-att"),
        ("done-quiet", "RT-14", "quiet-att"),
    ] {
        insert_ticket(&f, PROJECT, ticket, key, "done").await;
        seed_managed_attachment(&f, ticket, att_id).await;
    }
    // Control: with no other record naming it, the object is exclusive and
    // waits only for a backup before deletion.
    let quiet = store::closed_turn(&f.store, PROJECT, "done-quiet").await;
    assert_eq!(quiet.unwrap()["cause"], "done_evidence");
    let exclusive = [Some("backup_required".to_owned())];
    assert_eq!(original_reasons(&f, "done-quiet").await, exclusive);

    let turn = closed_turn_racing_a_job(&f, "done-race", "race-att").await;
    assert_eq!(turn["cause"], "done_evidence");
    assert_eq!(
        original_reasons(&f, "done-race").await,
        [Some("shared_reference".to_owned())],
        "a job written after the unlocked match must keep the object"
    );
}

/// Run a closed turn on `ticket`. While it waits at the removal fence, after
/// its due check at a snapshot, a foreign job that names `att_id` commits.
async fn closed_turn_racing_a_job(f: &Fixture, ticket: &str, att_id: &str) -> Value {
    let mut removal = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .execute(&mut *removal)
        .await
        .unwrap();
    let race = async {
        wait_for_removal_fence(&f.pool).await;
        let details = json!({"attachment_id": att_id});
        insert_job(f, OTHER_PROJECT, "race-job", details).await;
        removal.commit().await.unwrap();
    };
    let turn = store::closed_turn(&f.store, PROJECT, ticket);
    let (turn, ()) = tokio::join!(turn, race);
    turn.unwrap()
}

/// The reason recorded for each original in the ticket's done-evidence job.
async fn original_reasons(f: &Fixture, ticket: &str) -> Vec<Option<String>> {
    sqlx::query_scalar(
        "SELECT i.reason FROM checklist.storage_job_items i
         JOIN checklist.storage_jobs j ON j.id=i.job_id
         WHERE j.project_id=$1 AND j.task_id=$2 AND j.cause='done_evidence'
           AND i.section='originals'
         ORDER BY i.ordinal",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_all(&f.pool)
    .await
    .unwrap()
}

async fn wait_for_removal_fence(pool: &PgPool) {
    for _ in 0..1000 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                AND wait_event_type='Lock' AND query LIKE '%store_removal_fence%FOR UPDATE%')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("the closed turn never reached the removal fence");
}

async fn insert_job(f: &Fixture, project: &str, id: &str, details: Value) {
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,revision,kind,state,details)
         VALUES ($1,$2,1,'attachment_import','completed',$3)",
    )
    .bind(id)
    .bind(project)
    .bind(details)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// The (job, target) pairs that the storage-job match finds.
pub(crate) async fn job_hits(db: &mut PgConnection, targets: &[&str]) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT j.id::text,e.target FROM ({JOB_EDGES}) e
         JOIN checklist.storage_jobs j
           ON checklist.epic_reference_source_id('storage_jobs','record',jsonb_build_object('id',j.id))::text
              =e.source_id"
    )))
    .bind(targets)
    .bind(100_i64)
    .fetch_all(db)
    .await
    .unwrap();
    found.sort_unstable();
    found
}

/// A job is matched through every one of its string columns, including
/// columns added later, once the guard jobs below populate them.
pub(crate) async fn job_match_covers_every_storage_job_column() {
    let f = init_fixture().await;
    insert_ticket(&f, PROJECT, "open-ticket", "RT-1", "open").await;
    let mut tx = f.pool.begin().await.unwrap();
    seed_column_guard_jobs(&mut tx).await;
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT column_name::text,data_type::text FROM information_schema.columns
         WHERE table_schema='checklist' AND table_name='storage_jobs'
           AND data_type IN ('text','uuid','character varying','jsonb')
         ORDER BY ordinal_position",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(columns.iter().any(|(name, _)| name == "legacy_payload_id"));
    for (column, data_type) in columns {
        let path = if data_type == "jsonb" {
            "{guard}"
        } else {
            "{}"
        };
        let found: Option<(String, String)> = sqlx::query_as(
            "SELECT id::text,to_jsonb(j)->$1#>>$2::text[] FROM checklist.storage_jobs j
             WHERE id LIKE 'guard-%' AND to_jsonb(j)->$1#>>$2::text[] IS NOT NULL
             ORDER BY id LIMIT 1",
        )
        .bind(&column)
        .bind(path)
        .fetch_optional(&mut *tx)
        .await
        .unwrap();
        let Some((job, value)) = found else {
            panic!("populate storage_jobs.{column} in the column guard jobs");
        };
        let found = job_hits(&mut tx, &[value.as_str()]).await;
        assert!(
            found.contains(&(job, value.clone())),
            "the storage-job match ignores storage_jobs.{column}"
        );
    }
    tx.rollback().await.unwrap();
}

/// Two jobs that together set every string column. The caller rolls back, so
/// the deferred foreign keys are never checked.
async fn seed_column_guard_jobs(tx: &mut PgConnection) {
    let payload = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,0,sha256(''),0)",
    )
    .bind(payload)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.storage_jobs(id,project_id,task_id,cause,media_round_id,
             descriptor_page_generation,revision,kind,state,parent_principal,parent_command_id,
             last_error_code,details,summary,legacy_payload_id)
         VALUES ('guard-ticket',$1,'open-ticket','guard-cause',NULL,'guard-generation',1,
                 'guard-kind','guard-state','guard-principal','guard-command','GUARD_ERROR',
                 '{\"guard\":\"guard-details\"}','{\"guard\":\"guard-summary\"}',$2),
                ('guard-round',$1,NULL,'media_round_delete','guard-media-round',NULL,1,
                 'archive_cleanup','completed',NULL,NULL,NULL,'{}','{}',NULL)",
    )
    .bind(PROJECT)
    .bind(payload)
    .execute(&mut *tx)
    .await
    .unwrap();
}
