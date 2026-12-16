//! Opt-in measurement at production scale (about 22,000 storage jobs and
//! 120,000 items). Run it with
//! `cargo test --test retention_measure -- --ignored fence_hold --nocapture`.
//! It reports how long the corpus fence stays unavailable to another session
//! and how long a concurrent command insert waits. The baseline holds the
//! fence across the full storage-job match, as the retention turns did before.

use super::identity_fixture::{Fixture, PROJECT};
use super::job_sql::full_walk;
use super::support::{
    bounded_write, fence_free, init_fixture, insert_fixture_command, seed_bulk_storage_jobs,
    seed_done_tickets_and_shared_object,
};
use checklist_store_runtime::retention_records as store;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) struct Observed {
    elapsed: Duration,
    fence_hold: Duration,
    write_wait: Duration,
    writes: usize,
    refused_writes: usize,
}

impl Observed {
    pub(crate) fn report(&self, label: &str) {
        println!(
            "{label}: fence unavailable {:?} at most, command insert {:?} at most \
             ({} inserts, {} refused), {:?} in all",
            self.fence_hold, self.write_wait, self.writes, self.refused_writes, self.elapsed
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
    // An insert also waits for a pool connection and the CPU, so its bound is
    // looser than the fence's under a loaded host.
    for after in [&turn, &page] {
        assert_eq!(after.refused_writes, 0);
        assert!(after.fence_hold * 4 < before.fence_hold);
        assert!(after.write_wait * 2 < before.write_wait);
    }
}

/// The shape before this change: the fence held across the store-wide match
/// for the closed ticket's owned rows.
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
    let (_, fence_hold, (write_wait, writes, refused_writes)) =
        tokio::join!(run, longest_fence_hold(f, &done), command_writes(f, &done));
    Observed {
        elapsed: started.elapsed(),
        fence_hold,
        write_wait,
        writes,
        refused_writes,
    }
}

/// The longest run in which `FOR SHARE NOWAIT` on the fence kept failing.
async fn longest_fence_hold(f: &Fixture, done: &AtomicBool) -> Duration {
    let (mut longest, mut held_since) = (Duration::ZERO, None::<Instant>);
    while !done.load(Ordering::SeqCst) {
        let probed = Instant::now();
        if fence_free(&f.pool).await {
            let held = held_since.take().map(|since| probed - since);
            longest = longest.max(held.unwrap_or_default());
        } else {
            held_since.get_or_insert(probed);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let held = held_since.map(|since| since.elapsed());
    longest.max(held.unwrap_or_default())
}

/// Command inserts take the fence `FOR SHARE` through `retention_proof_lock`.
/// Returns the longest insert, the insert count and the refused inserts.
async fn command_writes(f: &Fixture, done: &AtomicBool) -> (Duration, usize, usize) {
    let (mut longest, mut writes, mut refused) = (Duration::ZERO, 0, 0);
    while !done.load(Ordering::SeqCst) {
        let begun = Instant::now();
        if insert_command(f).await.is_err() {
            refused += 1;
        }
        longest = longest.max(begun.elapsed());
        writes += 1;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    (longest, writes, refused)
}

async fn insert_command(f: &Fixture) -> Result<(), sqlx::Error> {
    let mut tx = bounded_write(&f.pool).await?;
    insert_fixture_command(&mut tx).await?;
    tx.commit().await
}
