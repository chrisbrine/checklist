//! CL-682: a closed-ticket purge matches every receipt outside the corpus
//! fence, and finds the events it scrubs through the structural index. Under
//! the fence it rereads only the receipts written since that match.

use super::fence_scan::wait_for_removal_fence;
use super::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use super::purge_fixture::{
    NOTE, TICKET, aged_fixture, bulk_receipts, event, receipt, unrelated_events,
};
use super::table_gate::table_waits;
use checklist_store_retention::retention_records::{self as retention, lifecycle};
use checklist_store_runtime::retention_records as store;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// The first line of `receipts_since.sql`. Activity text is cut at
/// `track_activity_query_size`, so the mark is taken from the start.
const REREAD_MARK: &str = "Run under the corpus fence after an unlocked";

/// The store-wide receipt match runs at the snapshot before the corpus
/// fence; under the fence the turn rereads only what changed since.
pub(crate) async fn receipt_match_runs_outside_the_corpus_fence() {
    let f = aged_fixture().await;
    // Three pages of receipts; the named one sorts after every bulk one.
    bulk_receipts(&f.pool, 1, 12_000).await;
    let turn = store::closed_turn(&f.store, PROJECT, TICKET);
    let (turn, waits) = table_waits(&f.pool, "checklist.commands", turn).await;
    assert_eq!(turn.unwrap()["task"]["purged"], true);
    // Only the receipt statements touch commands; their text is cut at
    // `track_activity_query_size`, so tell reads from the expiring update.
    let (rereads, matches): (Vec<_>, Vec<_>) = waits
        .iter()
        .filter(|wait| !wait.query.trim_start().starts_with("UPDATE"))
        .partition(|wait| wait.query.contains(REREAD_MARK));
    assert!(!matches.is_empty(), "the receipt match never ran");
    for wait in matches {
        assert!(
            wait.fence_free,
            "a store-wide receipt match ran under the corpus fence: {}",
            wait.query
        );
    }
    assert_eq!(rereads.len(), 1, "one receipt reread under the fence");
    assert!(!rereads[0].fence_free);
    assert_eq!(state(&f.pool, "named-receipt").await, "expired");
}

/// Under the fence the turn reads the events that name the ticket through
/// the index, not every event of the project.
pub(crate) async fn purge_reads_only_events_that_name_the_ticket() {
    let f = aged_fixture().await;
    unrelated_events(&f.pool, 5_000).await;
    let mut snap = f.pool.begin().await.unwrap();
    let scan = lifecycle::closed_due(&mut snap, PROJECT, TICKET)
        .await
        .unwrap()
        .expect("the ticket is due");
    snap.commit().await.unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    let ready = retention::lock_plan_inputs(&mut tx, PROJECT).await.unwrap();
    let before = events_read(&mut tx).await;
    let turn = lifecycle::closed_turn(&mut tx, PROJECT, TICKET, Uuid::nil(), ready, &scan)
        .await
        .unwrap();
    let read = events_read(&mut tx).await - before;
    assert!(matches!(turn, lifecycle::ClosedTurn::Applied { .. }));
    // The named event, read once to match and once to scrub, plus slack.
    assert!(
        read <= 20,
        "the fenced purge read {read} of 5001 project events"
    );
    tx.rollback().await.unwrap();
}

/// Event rows this transaction read from every `events` partition.
async fn events_read(db: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(COALESCE(seq_tup_read,0)+COALESCE(idx_tup_fetch,0)),0)::bigint
         FROM pg_stat_xact_user_tables
         WHERE relid IN (SELECT inhrelid FROM pg_inherits
                         WHERE inhparent='checklist.events'::regclass)",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

/// A receipt and an event that name the ticket commit after the unlocked
/// match and before the fence. The purge still expires and scrubs them; a
/// receipt protected in that window keeps the ticket.
pub(crate) async fn purge_covers_receipts_and_events_written_after_the_match() {
    let f = aged_fixture().await;
    let race = async {
        receipt(&f.pool, "late-receipt", json!({"note": NOTE}), false).await;
        event(&f.pool, PROJECT, Some(TICKET), json!({"late": true})).await;
    };
    let turn = closed_turn_racing(&f, race).await;
    assert_eq!(turn["task"]["purged"], true, "{turn}");
    assert_eq!(state(&f.pool, "late-receipt").await, "expired");
    let scrubbed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.events WHERE project_id=$1 AND visibility='purged'",
    )
    .bind(PROJECT)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(scrubbed, 2, "the early and the late event are scrubbed");

    let f = aged_fixture().await;
    let race = sqlx::query(
        "UPDATE checklist.commands SET protected_refcount=1 WHERE command_id='named-receipt'",
    )
    .execute(&f.pool);
    let turn = closed_turn_racing(&f, async { race.await.map(drop).unwrap() }).await;
    assert_eq!(turn["reason"], "PURGE_RECEIPT_PROTECTED", "{turn}");
}

/// Run the closed turn; while it waits at the removal fence, after its
/// unlocked match, run `race` to completion.
async fn closed_turn_racing(f: &Fixture, race: impl std::future::Future<Output = ()>) -> Value {
    let mut removal = f.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .execute(&mut *removal)
        .await
        .unwrap();
    let racing = async {
        wait_for_removal_fence(&f.pool).await;
        race.await;
        removal.commit().await.unwrap();
    };
    let (turn, ()) = tokio::join!(store::closed_turn(&f.store, PROJECT, TICKET), racing);
    turn.unwrap()
}

async fn state(pool: &PgPool, command: &str) -> String {
    sqlx::query_scalar("SELECT state FROM checklist.commands WHERE command_id=$1")
        .bind(command)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The indexed history scrubs exactly the events the full project match
/// names, including an event the index could not prove.
pub(crate) async fn indexed_history_matches_the_full_project_match() {
    let f = aged_fixture().await;
    let big = "x".repeat(2_000_100);
    for (project, entity, payload) in [
        (PROJECT, Some(TICKET), json!({"kind": "entity only"})),
        (PROJECT, None, json!({"deep": {"list": [1, TICKET]}})),
        (PROJECT, None, json!({ TICKET: true })),
        (PROJECT, None, json!({"text": format!("see {TICKET}")})),
        (PROJECT, None, json!({"n": 5})),
        (PROJECT, None, json!({"oversized": big, "task_id": TICKET})),
        (OTHER_PROJECT, None, json!({"task_id": TICKET})),
    ] {
        event(&f.pool, project, entity, payload).await;
    }
    sqlx::query("UPDATE checklist.events SET actor=$1 WHERE payload->>'n'='5'")
        .bind(TICKET)
        .execute(&f.pool)
        .await
        .unwrap();
    let expected: Vec<i64> = sqlx::query_scalar(
        "SELECT seq FROM checklist.events WHERE project_id=$1
           AND (entity_id=ANY($2) OR checklist.retention_references(payload,$2)) ORDER BY seq",
    )
    .bind(PROJECT)
    .bind([TICKET, NOTE])
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        expected.len(),
        5,
        "the fixture names the ticket in five events"
    );
    let turn = store::closed_turn(&f.store, PROJECT, TICKET).await.unwrap();
    assert_eq!(turn["counts"]["history_events"], expected.len(), "{turn}");
    let scrubbed: Vec<i64> = sqlx::query_scalar(
        "SELECT seq FROM checklist.events WHERE visibility='purged' ORDER BY seq",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(scrubbed, expected);
}
