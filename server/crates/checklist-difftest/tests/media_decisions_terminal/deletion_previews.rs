//! CL-886 (f-1): `media_round_delete` must retire queued and running `media_intake_preview`
//! operations whose intent names removed round records, so removed data can never resurface.

use crate::deletions::{Deletions, SLICE, answer};
use crate::identity_fixture::{PROJECT, sign_command};
use crate::owner_scope::{OWNER_CALLER, PROJECT_SCOPE};
use crate::permit::Permit;
use crate::round_fixture::fault;
use checklist_store_admission::{
    OperationRun, OperationState, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork,
    queues::{Lease, WorkerLane},
};
use checklist_store_core::Error;
use checklist_store_media_authoring::Method as A;
use checklist_store_media_intake::Method as Intake;
use serde_json::{Value, json};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn direct_round_deletion_retires_waiting_and_running_previews_naming_removed_records() {
    verify_preview_retirement(false).await;
}

#[checklist_test_pg::pg_test]
async fn journaled_round_deletion_retires_waiting_and_running_previews_naming_removed_records() {
    verify_preview_retirement(true).await;
}

struct SeededPreviews {
    retired_ids: [Uuid; 4],
    running: [(Uuid, Lease, OperationRun); 2],
    unrelated_r2: Uuid,
}

async fn verify_preview_retirement(journaled: bool) {
    let deletions = Deletions::new(SLICE).await;
    let (r1, item_id, r2) = seed_two_rounds(&deletions).await;
    let r1_id = r1["id"].as_str().unwrap().to_owned();
    let r2_id = r2["id"].as_str().unwrap().to_owned();
    let previews = seed_previews(&deletions, &r1_id, &item_id, &r2_id).await;
    if journaled {
        seed_journal_history(&deletions, &r1_id).await;
    }

    let del_op = deletions.delete(&r1).await;
    finish_only_deletion(&deletions, del_op).await;
    assert_eq!(deletions.round_state(&r1).await.as_deref(), Some("tombstone"));

    assert_all_retired(&deletions, previews.retired_ids, previews.running).await;
    assert_no_leaked_records(&deletions, &r2_id, &r1_id, &item_id).await;
    assert_unrelated_survives(&deletions, previews.unrelated_r2).await;
}

async fn assert_unrelated_survives(deletions: &Deletions, unrelated_r2: Uuid) {
    // An unrelated waiting preview on R2 survives and finishes cleanly under the new epoch.
    assert_eq!(
        observe(deletions, unrelated_r2).await.unwrap().state,
        OperationState::Queued
    );
    assert_eq!(
        deletions.finish(unrelated_r2).await,
        ("succeeded".into(), None)
    );
}

async fn seed_previews(
    deletions: &Deletions,
    r1_id: &str,
    item_id: &str,
    r2_id: &str,
) -> SeededPreviews {
    let waiting_r2 = submit_preview(deletions, r2_id, r1_id).await;
    let running_r2_id = submit_preview(deletions, r2_id, item_id).await;
    let (r2_lease, r2_run) = start_preview(deletions, running_r2_id).await;
    let waiting_r1 = submit_preview(deletions, r1_id, "waiting on doomed round").await;
    let running_r1_id = submit_preview(deletions, r1_id, "running on doomed round").await;
    let (r1_lease, r1_run) = start_preview(deletions, running_r1_id).await;
    let unrelated_r2 = submit_preview(deletions, r2_id, "unrelated live preview").await;
    SeededPreviews {
        retired_ids: [waiting_r2, running_r2_id, waiting_r1, running_r1_id],
        running: [
            (running_r2_id, r2_lease, r2_run),
            (running_r1_id, r1_lease, r1_run),
        ],
        unrelated_r2,
    }
}

async fn seed_journal_history(deletions: &Deletions, r1_id: &str) {
    for n in 0..70 {
        answer(
            deletions.pool(),
            Some(PROJECT),
            &format!("hist-{n:03}"),
            &json!({"r": r1_id}),
        )
        .await;
    }
}

async fn assert_all_retired(
    deletions: &Deletions,
    retired_ids: [Uuid; 4],
    running: [(Uuid, Lease, OperationRun); 2],
) {
    for id in retired_ids {
        assert_preview_retired(deletions, id).await;
    }
    for (id, lease, run) in running {
        assert_running_preview_cannot_resurrect(deletions, id, &lease, &run).await;
    }
}

async fn seed_two_rounds(deletions: &Deletions) -> (Value, String, Value) {
    let r1 = deletions
        .h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Doomed round"}),
        )
        .await;
    let item = deletions
        .h
        .author(
            A::ItemCreate,
            &json!({"round_id":r1["id"],"title":"Doomed item"}),
        )
        .await;
    let item_id = item["id"].as_str().unwrap().to_owned();
    let rev = deletions.h.header(&r1["id"], false).await["revision"].clone();
    let r1 = deletions
        .h
        .author(
            A::RoundCancel,
            &json!({"round_id":r1["id"],"reason":"Retire","expected_revision":rev}),
        )
        .await;
    let r2 = deletions
        .h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Live round"}),
        )
        .await;
    (r1, item_id, r2)
}

async fn submit_preview(deletions: &Deletions, round_id: &str, text: &str) -> Uuid {
    let args = json!({"round_id":round_id,"text":text});
    let signed = sign_command(&deletions.h.fixture, Intake::Preview.name(), Some(PROJECT), &args)
        .await;
    let receipt = deletions
        .services
        .intake
        .write(
            &deletions.h.fixture.owner.access_token,
            Intake::Preview,
            PROJECT,
            &args,
            signed.mutation(),
        )
        .await
        .map_err(fault)
        .unwrap();
    let ReceiptOutcome::Operation(op) = receipt.outcome else {
        panic!("preview should queue");
    };
    op.id
}

async fn start_preview(deletions: &Deletions, id: Uuid) -> (Lease, OperationRun) {
    let target = id.to_string();
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()
             +CASE WHEN target_id=$1 THEN interval '0' ELSE interval '1 hour' END
         WHERE kind='operation' AND state='ready'",
    )
    .bind(&target)
    .execute(deletions.pool())
    .await
    .unwrap();
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = deletions
        .h
        .fixture
        .store
        .claim_jobs(&lane, 1)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(lease.target_id, target);
    let run = deletions
        .h
        .fixture
        .store
        .start_operation(OWNER_CALLER, PROJECT_SCOPE, id, &lease, &Permit)
        .await
        .unwrap();
    (lease, run)
}

async fn finish_only_deletion(deletions: &Deletions, del_op: Uuid) {
    let target = del_op.to_string();
    for _ in 0..60 {
        let state = deletions.outcome(del_op).await;
        if !matches!(state.0.as_str(), "queued" | "running") {
            assert_eq!(state, ("succeeded".into(), None));
            return;
        }
        sqlx::query(
            "UPDATE checklist.worker_jobs
             SET available_at=CASE WHEN target_id=$1 THEN clock_timestamp()
                                   ELSE clock_timestamp()+interval '1 hour' END
             WHERE state='ready'",
        )
        .bind(&target)
        .execute(deletions.pool())
        .await
        .unwrap();
        deletions
            .h
            .fixture
            .service
            .production_operation_turn(Uuid::new_v4(), &deletions.services)
            .await
            .expect("deletion turn");
    }
    panic!("deletion never finished");
}

async fn assert_preview_retired(deletions: &Deletions, id: Uuid) {
    assert!(
        matches!(observe(deletions, id).await, Err(Error::ResultExpired)),
        "retired preview {id} must report ResultExpired"
    );
    let row: (String, bool, String, String) = sqlx::query_as(
        "SELECT o.state, o.intent IS NULL AND o.intent_payload_id IS NULL, c.state, j.state
         FROM checklist.operations o
         JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.command_id)
         JOIN checklist.worker_jobs j ON j.kind='operation' AND j.target_id=o.id::text
         WHERE o.id=$1",
    )
    .bind(id)
    .fetch_one(deletions.pool())
    .await
    .unwrap();
    assert_eq!(
        row,
        ("failed".into(), true, "expired".into(), "complete".into()),
        "retired preview {id} left residual state"
    );
}

async fn assert_running_preview_cannot_resurrect(
    deletions: &Deletions,
    id: Uuid,
    lease: &Lease,
    run: &OperationRun,
) {
    let result = deletions
        .h
        .fixture
        .store
        .finish_operation((OWNER_CALLER, PROJECT_SCOPE), run, lease, &Permit, async |_| {
            Ok(TransactionWork::new(Terminal::Success(
                ReceiptBody::Inline(json!({"resurrected":true})),
            )))
        })
        .await;
    assert!(
        matches!(result, Err(Error::LeaseLost)),
        "retired running preview {id} must not re-queue or finish: {result:?}"
    );
    assert!(matches!(
        observe(deletions, id).await,
        Err(Error::ResultExpired)
    ));
}

async fn assert_no_leaked_records(deletions: &Deletions, r2_id: &str, r1_id: &str, item_id: &str) {
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records
         WHERE project_id=$1 AND round_id=$2
           AND (details::text LIKE '%'||$3||'%' OR details::text LIKE '%'||$4||'%')",
    )
    .bind(PROJECT)
    .bind(r2_id)
    .bind(r1_id)
    .bind(item_id)
    .fetch_one(deletions.pool())
    .await
    .unwrap();
    assert_eq!(leaked, 0, "deleted round records leaked into live round R2");
}

async fn observe(
    deletions: &Deletions,
    id: Uuid,
) -> Result<checklist_store_admission::Operation, Error> {
    deletions
        .h
        .fixture
        .store
        .operation_get(OWNER_CALLER, PROJECT_SCOPE, id, &Permit)
        .await
}
