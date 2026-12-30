//! CL-828: the search for the answers that a round deletion retires. It reads them in slices
//! before the corpus fence and rereads only the changed ones under it.

use crate::deletions::{Deletions, SLICE, answer, state, stored_answer, unrelated_answers};
use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use checklist_store_core::Error;
use checklist_store_media_decisions::ReceiptScan;
use serde_json::json;
use sqlx::PgPool;
use std::time::Duration;

const KEYS: [&str; 2] = ["round-key", "item:key_2"];
const FRESH: Duration = Duration::from_secs(900);

/// The answers that name a key, by the function that the deletion used before.
async fn named_by_function(db: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.command_id::text FROM checklist.commands c
         WHERE c.state IN ('succeeded','failed') AND c.media_redaction_job_id IS NULL
           AND (c.project_id=$1 OR c.project_id IS NULL OR EXISTS (SELECT FROM checklist.operations o
             WHERE o.removal_scope='store' AND o.principal=c.principal
               AND c.command_id IN (o.command_id,o.error_command_id)))
           AND (checklist.retention_references(c.result,$2)
             OR checklist.retention_references(checklist.retention_receipt_payload(c.payload_id),$2))
         ORDER BY c.command_id COLLATE \"C\"",
    )
    .bind(PROJECT)
    .bind(&KEYS[..])
    .fetch_all(db)
    .await
    .unwrap()
}

/// Answers at every edge of the match. The prefix orders them around the unrelated ones.
async fn seed_edges(db: &PgPool) {
    for (id, project, result) in [
        ("a-value", Some(PROJECT), json!({"id":"round-key"})),
        ("a-name", Some(PROJECT), json!([{"item:key_2":null}])),
        ("a-longer", Some(PROJECT), json!({"id":"round-key-2"})),
        ("a-inside", Some(PROJECT), json!("see round-key")),
        ("z-no-project", None, json!({"deep":[[["item:key_2"]]]})),
        ("z-other", Some(OTHER_PROJECT), json!({"id":"round-key"})),
        ("z-store", Some(OTHER_PROJECT), json!({"id":"round-key"})),
    ] {
        answer(db, project, id, &result).await;
    }
    for (id, raw, part) in [
        ("a-body", r#"{"id":"round-key"}"#, 262_144),
        ("z-escaped", r#"{"id":"r\u006fund\u002Dkey"}"#, 262_144),
        ("z-split", r#"{"text":"éé","id":"item:key_2"}"#, 5),
        ("z-twice", r#"{"id":"round-key","id":0}"#, 262_144),
        ("z-damaged", r#"{"id":"round-key"}"#, 7),
    ] {
        stored_answer(db, id, raw, part).await;
    }
    sqlx::raw_sql(
        "UPDATE checklist.payloads p SET sha256=sha256('other'::bytea) FROM checklist.commands c
            WHERE c.command_id='z-damaged' AND p.id=c.payload_id;
         INSERT INTO checklist.operations(id,principal,command_id,project_id,revision,method,
            incarnation,intent_digest,state,removal_scope,created_at,terminal_at)
         SELECT gen_random_uuid(),principal,command_id,project_id,1,'fixture',incarnation,digest,
            'succeeded','store',clock_timestamp(),clock_timestamp()
         FROM checklist.commands WHERE command_id='z-store';
         INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
            admitted_at,state)
         SELECT 'receipt-fixture','a-open',project_id,'fixture',digest,incarnation,
            clock_timestamp(),'accepted' FROM checklist.commands WHERE command_id='a-value';",
    )
    .execute(db)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn a_sliced_scan_finds_exactly_what_the_function_finds() {
    let deletions = Deletions::new(SLICE).await;
    let db = deletions.pool();
    seed_edges(db).await;
    unrelated_answers(db, 6_000).await;
    // Both writers are older than the first page. One commits during the scan, one after it.
    let mut during = db.begin().await.unwrap();
    answer(&mut *during, Some(PROJECT), "a-during", &json!(KEYS[0])).await;
    let mut late = db.begin().await.unwrap();
    answer(&mut *late, Some(PROJECT), "a-late", &json!(KEYS[1])).await;

    let mut reader = db.acquire().await.unwrap();
    let mut scan = ReceiptScan::new(Duration::ZERO, FRESH);
    assert!(!scan.cover(&mut reader, PROJECT, &KEYS).await.unwrap());
    assert!(matches!(
        scan.caught_up(&mut reader).await,
        Err(Error::Conflict)
    ));
    during.commit().await.unwrap();
    // The walk has passed this command. Its answer arrives now.
    sqlx::query(
        "UPDATE checklist.commands SET state='failed',terminal_at=clock_timestamp(),
            result='{\"id\":\"round-key\"}' WHERE command_id='a-open'",
    )
    .execute(db)
    .await
    .unwrap();
    let mut slices = 1;
    while !scan.cover(&mut reader, PROJECT, &KEYS).await.unwrap() {
        slices += 1;
    }
    assert!(slices >= 4, "three pages and the payloads: {slices}");
    let found = |scan: &ReceiptScan| -> Vec<String> {
        scan.named().1.into_iter().map(str::to_owned).collect()
    };
    let expected = [
        "a-body",
        "a-during",
        "a-name",
        "a-open",
        "a-value",
        "z-escaped",
        "z-no-project",
        "z-split",
        "z-store",
    ];
    assert_eq!(found(&scan), expected);
    assert_eq!(named_by_function(db).await, expected);

    late.commit().await.unwrap();
    assert_eq!(found(&scan), expected);
    let scan = scan.caught_up(&mut reader).await.unwrap();
    assert_eq!(found(&scan), named_by_function(db).await);
    assert!(found(&scan).contains(&"a-late".to_owned()));
    assert!(!scan.covers(OTHER_PROJECT, KEYS) && !scan.covers(PROJECT, ["third-key"]));
}

/// The first read may take longer than a finished scan stays fresh. A finished one that waited so
/// long reads everything again.
#[checklist_test_pg::pg_test]
async fn a_slow_first_read_ends_and_only_a_finished_scan_gets_old() {
    let deletions = Deletions::new(SLICE).await;
    let db = deletions.pool();
    answer(db, Some(PROJECT), "a-value", &json!(KEYS[0])).await;
    unrelated_answers(db, 6_000).await;
    let mut reader = db.acquire().await.unwrap();
    let fresh = Duration::from_millis(200);
    let mut scan = ReceiptScan::new(Duration::ZERO, fresh);
    assert!(!scan.cover(&mut reader, PROJECT, &KEYS).await.unwrap());
    let started = std::time::Instant::now();
    // As a deletion does it: go on with the read, then ask for the members again.
    for _ in 0..2 {
        tokio::time::sleep(fresh).await;
        scan.resume(&mut reader).await.unwrap();
    }
    assert!(started.elapsed() > fresh * 2);
    assert!(scan.cover(&mut reader, PROJECT, &KEYS).await.unwrap());
    assert_eq!(scan.named().1, ["a-value"]);
    tokio::time::sleep(fresh * 2).await;
    assert!(!scan.cover(&mut reader, PROJECT, &KEYS).await.unwrap());
}

#[checklist_test_pg::pg_test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deletion_that_loses_its_lease_during_the_scan_goes_on_later() {
    let mut deletions = Deletions::new(Duration::ZERO).await;
    let round = deletions.canceled_round("Lost lease").await;
    let id = round["id"].as_str().unwrap().to_owned();
    let db = deletions.pool().clone();
    unrelated_answers(&db, 14_000).await;
    stored_answer(&db, "z-body", &json!({"round":id}).to_string(), 262_144).await;
    answer(&db, Some(PROJECT), "z-value", &json!({"round":id})).await;
    let operation = deletions.delete(&round).await;
    // One turn reads five of the six pages, and the next one the payload after them.
    assert!(deletions.turn().await.unwrap());
    assert_eq!(deletions.outcome(operation).await.0, "running");

    let mut held = db.begin().await.unwrap();
    sqlx::query("LOCK TABLE checklist.payload_parts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();
    let steal = async {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second'
             WHERE target_id=$1 AND state='leased'",
        )
        .bind(operation.to_string())
        .execute(&db)
        .await
        .unwrap();
        held.commit().await.unwrap();
    };
    let reads = "payload_parts part WHERE part.payload_id=c.payload_id";
    let turn = deletions.turn_blocked_at(reads, steal).await;
    assert!(matches!(turn, Err(Error::LeaseLost)), "{turn:?}");
    assert_eq!(deletions.outcome(operation).await.0, "running");
    let untouched = deletions.round_state(&round).await;
    assert_eq!(untouched.as_deref(), Some("canceled"));
    assert_eq!(state(&db, "z-value").await, ("succeeded".into(), true));

    // Another process has none of the pages in memory.
    deletions.restart(Duration::ZERO);
    let ended = deletions.finish(operation).await;
    assert_eq!(ended, ("succeeded".into(), None));
    let deleted = deletions.round_state(&round).await;
    assert_eq!(deleted.as_deref(), Some("tombstone"));
    for id in ["z-body", "z-value"] {
        assert_eq!(state(&db, id).await, ("expired".into(), false), "{id}");
    }
    assert!(state(&db, "m-00000001").await.1);
}

#[checklist_test_pg::pg_test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_between_the_scan_and_the_fence_stops_the_deletion() {
    let deletions = Deletions::new(SLICE).await;
    let round = deletions.canceled_round("Late write").await;
    let result = json!({"round":round["id"]});
    let db = deletions.pool().clone();
    answer(&db, Some(PROJECT), "a-early", &result).await;
    let operation = deletions.delete(&round).await;

    // The open writer shares the corpus fence, so the deletion scans and then waits for it.
    let mut writer = db.begin().await.unwrap();
    answer(&mut *writer, Some(PROJECT), "a-late", &result).await;
    let commit = async { writer.commit().await.unwrap() };
    let fence = "epic_reference_fence WHERE singleton FOR UPDATE";
    let turn = deletions.turn_blocked_at(fence, commit).await;
    assert!(turn.expect("worker turn"));
    let refused = deletions.outcome(operation).await;
    let code = Some("MEDIA_CONTEXT_CHANGED".to_owned());
    assert_eq!(refused, ("failed".into(), code));
    let check: String = sqlx::query_scalar(
        "SELECT c.result->>'check' FROM checklist.operations o JOIN checklist.commands c
            ON (c.principal,c.command_id)=(o.principal,o.error_command_id) WHERE o.id=$1",
    )
    .bind(operation)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(check, "history");
    for id in ["a-early", "a-late"] {
        assert!(state(&db, id).await.1, "{id} keeps its answer");
    }

    let again = deletions.delete(&round).await;
    assert_eq!(deletions.finish(again).await, ("succeeded".into(), None));
    for id in ["a-early", "a-late"] {
        assert_eq!(state(&db, id).await, ("expired".into(), false), "{id}");
    }
}
