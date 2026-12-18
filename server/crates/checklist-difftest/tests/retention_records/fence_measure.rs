//! Opt-in production-scale retention measurement (`--ignored fence_hold --nocapture`).
//! Reports corpus, store-removal, and project-removal fence hold times plus command insert waits.

use super::identity_fixture::{Fixture, PROJECT};
use super::job_sql::full_walk;
use super::support::{
    bounded_write, init_fixture, insert_fixture_command, seed_bulk_storage_jobs,
    seed_done_tickets_and_shared_object,
};
use checklist_store_runtime::retention_records as store;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CORPUS_FENCE_SQL: &str =
    "SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE NOWAIT";
const STORE_FENCE_SQL: &str = "SELECT epoch FROM checklist.store_removal_fence FOR SHARE NOWAIT";
const PROJECT_FENCE_SQL: &str =
    "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE NOWAIT";

pub(crate) struct Observed {
    elapsed: Duration,
    fence_hold: Duration,
    store_removal_hold: Duration,
    project_removal_hold: Duration,
    write_wait: Duration,
    writes: usize,
    refused_writes: usize,
}

impl Observed {
    pub(crate) fn report(&self, label: &str) {
        println!(
            "{label}: corpus {:?}, store_removal {:?}, project_removal {:?} at most, \
             command insert {:?} at most ({} inserts, {} refused), {:?} in all",
            self.fence_hold,
            self.store_removal_hold,
            self.project_removal_hold,
            self.write_wait,
            self.writes,
            self.refused_writes,
            self.elapsed
        );
    }
}

pub(crate) async fn fence_hold_and_write_wait_at_production_scale() {
    let f = init_fixture().await;
    let att_id = seed_done_tickets_and_shared_object(&f).await;
    seed_bulk_storage_jobs(&f, att_id, 20_000).await;
    sqlx::query("ANALYZE checklist.storage_jobs, checklist.storage_job_items")
        .execute(&f.pool)
        .await
        .unwrap();

    let before = observe(&f, held_match(&f)).await;
    let turn = observe(&f, async {
        let turn = store::closed_turn(&f.store, PROJECT, "done-with-obj").await;
        assert_eq!(turn.unwrap()["cause"], "done_evidence");
    })
    .await;
    let page = observe(&f, async {
        let page = store::retire_cleanup_previews(&f.store, PROJECT, None).await;
        assert_eq!(page.unwrap(), (1, Some("exp-unreferenced".into())));
    })
    .await;
    before.report("fence held across the full match (before)");
    turn.report("closed turn (after)");
    page.report("preview page (after)");
    for after in [&turn, &page] {
        assert_eq!(after.refused_writes, 0);
        assert!(after.fence_hold * 4 < before.fence_hold);
        assert!(after.write_wait * 2 < before.write_wait);
    }
}

async fn held_match(f: &Fixture) {
    let targets: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.messages WHERE task_id='done-with-obj'
         UNION ALL SELECT id::text FROM checklist.attachments WHERE task_id='done-with-obj'
         UNION ALL SELECT 'done-with-obj'",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(full_walk()))
        .bind(&targets)
        .bind(160_001_i64)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

pub(crate) async fn observe(f: &Fixture, op: impl Future<Output = ()>) -> Observed {
    let done = AtomicBool::new(false);
    let started = Instant::now();
    let run = async {
        op.await;
        done.store(true, Ordering::SeqCst);
    };
    let (_, [fence_hold, store_removal_hold, project_removal_hold], writes_obs) =
        tokio::join!(run, longest_fence_holds(f, &done), command_writes(f, &done));
    let (write_wait, writes, refused_writes) = writes_obs;
    Observed {
        elapsed: started.elapsed(),
        fence_hold,
        store_removal_hold,
        project_removal_hold,
        write_wait,
        writes,
        refused_writes,
    }
}

async fn longest_fence_holds(f: &Fixture, done: &AtomicBool) -> [Duration; 3] {
    let mut state = [(Duration::ZERO, None::<Instant>); 3];
    while !done.load(Ordering::SeqCst) {
        let at = Instant::now();
        let probes = [
            row_free(&f.pool, CORPUS_FENCE_SQL, None).await,
            row_free(&f.pool, STORE_FENCE_SQL, None).await,
            row_free(&f.pool, PROJECT_FENCE_SQL, Some(PROJECT)).await,
        ];
        for (free, slot) in probes.into_iter().zip(&mut state) {
            record_probe(free, at, slot);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    state.map(|(max, since)| max.max(since.map_or(Duration::ZERO, |s| s.elapsed())))
}

fn record_probe(free: bool, at: Instant, (longest, since): &mut (Duration, Option<Instant>)) {
    if free {
        *longest = (*longest).max(since.take().map_or(Duration::ZERO, |s| at - s));
    } else {
        since.get_or_insert(at);
    }
}

async fn row_free(pool: &sqlx::PgPool, sql: &'static str, project: Option<&str>) -> bool {
    let mut tx = pool.begin().await.unwrap();
    let mut query = sqlx::query(sql);
    if let Some(id) = project {
        query = query.bind(id);
    }
    let free = query.execute(&mut *tx).await.is_ok();
    tx.rollback().await.unwrap();
    free
}

async fn command_writes(f: &Fixture, done: &AtomicBool) -> (Duration, usize, usize) {
    let (mut longest, mut writes, mut refused) = (Duration::ZERO, 0, 0);
    while !done.load(Ordering::SeqCst) {
        let begun = Instant::now();
        let ok = async {
            let mut tx = bounded_write(&f.pool).await?;
            insert_fixture_command(&mut tx).await?;
            tx.commit().await
        };
        if ok.await.is_err() {
            refused += 1;
        }
        longest = longest.max(begun.elapsed());
        writes += 1;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    (longest, writes, refused)
}
