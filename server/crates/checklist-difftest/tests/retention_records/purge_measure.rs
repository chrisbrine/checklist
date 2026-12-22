//! Opt-in CL-682 measurement at live size: a closed-ticket purge at about
//! 426,000 events and 30,000 receipts, then at 700,000 events and 200,000
//! receipts. Run it with
//! `cargo test --test retention_measure -- --ignored purge_fence --nocapture`.
//! "Before" holds the corpus fence across the old store-wide event match and
//! the full receipt match back to back, as `planning::select` did. "After" is
//! the closed turn. Each stage also times the matches alone and prints plans.

use super::fence_measure::observe;
use super::identity_fixture::{Fixture, PROJECT};
use super::purge_fixture::{
    aged_fixture, aged_ticket, bulk_receipts, event, receipt, unrelated_events,
};
use checklist_store_runtime::retention_records as store;
use serde_json::json;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::time::Instant;

const OLD_HISTORY: &str =
    "SELECT seq,id::text,encode(sha256(convert_to(payload::text,'UTF8')),'hex') AS hash
     FROM checklist.events
     WHERE project_id=$1 AND (entity_id=ANY($2) OR checklist.retention_references(payload,$2))
     ORDER BY seq LIMIT $3";
const CANDIDATES: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/history_candidates.sql");
const HISTORY: &str =
    include_str!("../../../checklist-store-retention/src/retention_records/history.sql");
/// The receipt match before CL-682: one statement over every receipt.
const OLD_RECEIPTS: &str = concat!(
    include_str!("purge_measure_old_head.sql"),
    include_str!("../../../checklist-store-retention/src/retention_records/receipts_match.sql"),
);
const LIMIT: i64 = 20_001;

pub(crate) async fn purge_fence_hold_at_live_size() {
    let f = aged_fixture().await;
    aged_ticket(&f.pool, "aged-purge-b", "aged-note-b", 31).await;
    for (ticket, note) in [("aged-purge", "aged-note"), ("aged-purge-b", "aged-note-b")] {
        history(&f, ticket, note).await;
    }
    grow(&f, 426_000, 30_000).await;
    stage(&f, ["aged-purge", "aged-note"], "426k events, 30k receipts").await;
    grow(&f, 700_000, 200_000).await;
    stage(
        &f,
        ["aged-purge-b", "aged-note-b"],
        "700k events, 200k receipts",
    )
    .await;
}

/// A long-lived ticket: 200 events and 50 receipts name it or its note.
async fn history(f: &Fixture, ticket: &str, note: &str) {
    for n in 0..200 {
        let entity = (n % 4 == 0).then_some(ticket);
        event(
            &f.pool,
            PROJECT,
            entity,
            json!({"task_id": ticket, "step": n}),
        )
        .await;
    }
    for n in 0..50 {
        let id = format!("{ticket}-receipt-{n}");
        receipt(
            &f.pool,
            &id,
            json!({"task": {"id": ticket, "notes": [note]}}),
            false,
        )
        .await;
    }
}

/// Add unrelated events and receipts up to the given store totals.
async fn grow(f: &Fixture, events: i64, receipts: i64) {
    let started = Instant::now();
    let mut have: i64 = scalar(f, "SELECT count(*) FROM checklist.events").await;
    while have < events {
        let batch = (events - have).min(50_000);
        unrelated_events(&f.pool, batch).await;
        have += batch;
    }
    let have: i64 = scalar(f, "SELECT count(*) FROM checklist.commands").await;
    bulk_receipts(&f.pool, have + 1, receipts).await;
    sqlx::query(
        "VACUUM ANALYZE checklist.events, checklist.event_ids, checklist.commands,
        checklist.epic_ref_targets, checklist.epic_ref_sources, checklist.epic_ref_edges,
        checklist.epic_ref_shapes, checklist.epic_ref_shape_keys, checklist.operations",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let refs: i64 = scalar(f, "SELECT count(*) FROM checklist.epic_ref_edges").await;
    println!(
        "grew to {events} events, {receipts} receipts, {refs} index rows in {:?}",
        started.elapsed()
    );
}

async fn stage(f: &Fixture, keys: [&str; 2], label: &str) {
    println!("== {label}");
    let old_history = timed(f, "old event match (store-wide)", OLD_HISTORY, keys, LIMIT).await;
    let candidates = timed(f, "index candidates", CANDIDATES, keys, 4 * LIMIT).await;
    explain(f, "indexed history", HISTORY, &candidates, keys).await;
    timed(
        f,
        "receipt match (one store-wide statement, as before)",
        OLD_RECEIPTS,
        keys,
        LIMIT,
    )
    .await;
    println!("old event match found {} events", old_history.len());

    let before = observe(f, held_old_shape(f, keys)).await;
    let after = observe(f, async {
        let turn = store::closed_turn(&f.store, PROJECT, keys[0])
            .await
            .unwrap();
        assert_eq!(turn["task"]["purged"], true, "{turn}");
        assert_eq!(turn["counts"]["history_events"], old_history.len());
        println!("closed turn counts: {}", turn["counts"]);
    })
    .await;
    before.report(&format!(
        "{label}: fence held across the old matches (before)"
    ));
    after.report(&format!("{label}: closed purge turn (after)"));
}

/// The old shape: the corpus fence held across the store-wide event match and
/// the full receipt match, back to back in one transaction.
async fn held_old_shape(f: &Fixture, keys: [&str; 2]) {
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    for sql in [OLD_HISTORY, OLD_RECEIPTS] {
        sqlx::query(sql)
            .bind(PROJECT)
            .bind(keys)
            .bind(LIMIT)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    }
    tx.rollback().await.unwrap();
}

/// Run a query on `$1` project, `$2` keys and `$3` limit; print its wall
/// time and plan; return the first column of each row as text.
async fn timed(f: &Fixture, label: &str, sql: &str, keys: [&str; 2], limit: i64) -> Vec<String> {
    let started = Instant::now();
    let rows: Vec<PgRow> = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(PROJECT)
        .bind(keys)
        .bind(limit)
        .fetch_all(&f.pool)
        .await
        .unwrap();
    println!("{label}: {} rows in {:?}", rows.len(), started.elapsed());
    let plan = format!("EXPLAIN (ANALYZE, BUFFERS) {sql}");
    let lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(plan))
        .bind(PROJECT)
        .bind(keys)
        .bind(limit)
        .fetch_all(&f.pool)
        .await
        .unwrap();
    println!("{}", lines.join("\n"));
    rows.iter().map(first_text).collect()
}

fn first_text(row: &PgRow) -> String {
    row.try_get::<String, _>(0)
        .or_else(|_| row.try_get::<i64, _>(0).map(|seq| seq.to_string()))
        .unwrap()
}

async fn explain(f: &Fixture, label: &str, sql: &str, candidates: &[String], keys: [&str; 2]) {
    let started = Instant::now();
    let plan = format!("EXPLAIN (ANALYZE, BUFFERS) {sql}");
    let lines: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(plan))
        .bind(PROJECT)
        .bind(candidates)
        .bind(keys)
        .bind(LIMIT)
        .fetch_all(&f.pool)
        .await
        .unwrap();
    println!(
        "{label} over {} candidates: {:?}\n{}",
        candidates.len(),
        started.elapsed(),
        lines.join("\n")
    );
}

async fn scalar(f: &Fixture, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&f.pool).await.unwrap()
}
