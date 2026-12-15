//! The store-wide storage-job match of the retention reference proof runs
//! outside the corpus fence. Under the fence, a closed turn or a preview page
//! rereads only the jobs written since that match.

use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::lock_starvation::{
    check_sql, init_fixture, insert_ticket, seed_bulk_storage_jobs,
    seed_done_tickets_and_shared_object, seed_managed_attachment,
};
use checklist_store_runtime::retention_records as store;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(crate) const ALL_JOBS: &str = concat!(
    include_str!("../../../checklist-store-retention/src/retention_records/jobs_all.sql"),
    include_str!("../../../checklist-store-retention/src/retention_records/job_edges.sql"),
);
const JOBS_SINCE: &str = concat!(
    include_str!("../../../checklist-store-retention/src/retention_records/jobs_since.sql"),
    include_str!("../../../checklist-store-retention/src/retention_records/job_edges.sql"),
);
/// Only the reread under the fence filters jobs by xmin.
const REREAD_MARK: &str = "age(xmin)";

/// One time a retention statement waited for `storage_job_items`.
struct ItemsWait {
    fence_free: bool,
    query: String,
}

pub(crate) async fn store_wide_job_match_runs_outside_the_corpus_fence() {
    let f = init_fixture().await;
    let att_id = seed_done_tickets_and_shared_object(&f).await;
    seed_bulk_storage_jobs(&f, att_id, 100).await;

    let turn = store::closed_turn(&f.store, PROJECT, "done-with-obj");
    let (turn, waits) = items_waits(&f.pool, turn).await;
    assert_eq!(turn.unwrap()["cause"], "done_evidence");
    assert_match_then_reread(&waits);

    let page = store::retire_cleanup_previews(&f.store, PROJECT, None);
    let (retired, waits) = items_waits(&f.pool, page).await;
    assert_eq!(retired.unwrap(), (1, Some("exp-unreferenced".into())));
    assert_match_then_reread(&waits);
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

/// The snapshot transaction reaches the items with the store-wide match, and
/// another session can take the corpus fence meanwhile. The transaction under
/// the fence reaches them first with the reread.
fn assert_match_then_reread(waits: &[ItemsWait]) {
    let (rereads, matches): (Vec<_>, Vec<_>) = waits
        .iter()
        .partition(|wait| wait.query.contains(REREAD_MARK));
    assert!(!matches.is_empty(), "the store-wide match never ran");
    for wait in matches {
        assert!(
            wait.fence_free,
            "a storage-job match ran under the corpus fence: {}",
            wait.query
        );
    }
    assert_eq!(rereads.len(), 1, "one reread under the fence");
    assert!(!rereads[0].fence_free);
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
/// its unlocked storage-job match, a foreign job that names `att_id` commits.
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

pub(crate) async fn job_reread_covers_every_write_after_the_horizon() {
    let f = init_fixture().await;
    let horizon = seed_jobs_around_a_horizon(&f).await;
    let mut db = f.pool.acquire().await.unwrap();
    let targets = ["old-token", "new-token"];
    let both = hits(&[("old-match", "old-token"), ("old-quiet", "new-token")]);
    assert_eq!(job_hits(&mut db, &targets, None).await, both);
    let changed = job_hits(&mut db, &targets, Some((&horizon, &[]))).await;
    assert_eq!(changed, hits(&[("old-quiet", "new-token")]));
    let matched = job_hits(&mut db, &targets, Some((&horizon, &["old-match"]))).await;
    assert_eq!(matched, both);
}

/// Two jobs before the returned horizon. After it, a new item that names
/// `new-token` joins the job without a match, and the items are frozen.
async fn seed_jobs_around_a_horizon(f: &Fixture) -> String {
    insert_job(f, PROJECT, "old-match", json!({"ref": "old-token"})).await;
    insert_job(f, PROJECT, "old-quiet", json!({"note": "quiet"})).await;
    // An exact horizon: this transaction follows both old jobs and precedes
    // every later write. The retention turns use their snapshot's xmin, which
    // is never newer, so they reread at least these jobs.
    let horizon: String = sqlx::query_scalar("SELECT pg_current_xact_id()::text")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    // A new item under an unchanged header, then frozen: the raw xmin stays.
    sqlx::query(
        "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,state,descriptor)
         VALUES ('old-quiet','objects',0,'removed','{\"ref\":\"new-token\"}')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("VACUUM (FREEZE) checklist.storage_job_items")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(
        check_sql(
            f,
            "SELECT relallfrozen>0 FROM pg_class WHERE oid='checklist.storage_job_items'::regclass"
        )
        .await
    );
    horizon
}

fn hits(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(job, target)| ((*job).to_owned(), (*target).to_owned()))
        .collect()
}

async fn job_hits(
    db: &mut PgConnection,
    targets: &[&str],
    since: Option<(&str, &[&str])>,
) -> Vec<(String, String)> {
    let query = match since {
        Some((horizon, matched)) => sqlx::query_as(JOBS_SINCE)
            .bind(targets)
            .bind(100_i64)
            .bind(horizon)
            .bind(matched),
        None => sqlx::query_as(ALL_JOBS).bind(targets).bind(100_i64),
    };
    let rows: Vec<(String, String, Option<String>, String)> = query.fetch_all(db).await.unwrap();
    let mut found: Vec<_> = rows
        .into_iter()
        .map(|(job, _, _, target)| (job, target))
        .collect();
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
        let found = job_hits(&mut tx, &[value.as_str()], None).await;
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
