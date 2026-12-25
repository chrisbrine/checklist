//! Pass 43 (CL-886): a purge ends the operations that name what it removes, and no other. An
//! operation that waits goes on, and one that runs starts again on the records that remain.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use checklist_domain::identity::Audience;
use checklist_store_admission::{
    Access, Authorize, Caller, Command, CommandDigest, CommandOutcome, IssuerKind, Operation,
    OperationRun, OperationState, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    TransactionWork, queues::Lease, queues::WorkerLane,
};
use checklist_store_core::Error;
use checklist_store_runtime::retention_records::closed_turn;
use identity_fixture::{Fixture, OWNER_ID, OWNER_PRINCIPAL, PROJECT};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const DOOMED: &str = "doomed-ticket";
const NOTE: &str = "doomed-note";
const PREVIEW: &str = "media_intake_preview";
const CALLER: Caller<'static> = Caller::Issuer {
    principal: OWNER_PRINCIPAL,
    id: OWNER_ID,
    kind: IssuerKind::OwnerDevice,
    generation: 1,
    authority_epoch: 1,
};
const SCOPE: Scope<'static> = Scope::Project {
    id: PROJECT,
    grant_generation: 1,
};

/// The fixture submits synthetic operations; the purge is the real one.
struct Permit;

impl Authorize for Permit {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        Ok(())
    }
}

#[tokio::test]
async fn a_purge_ends_only_the_operations_that_name_its_records() {
    let f = doomed_fixture().await;
    let running = submit(&f, PREVIEW, json!({"text":"unrelated, running"})).await;
    let started = start(&f, running).await;
    let named = submit(&f, PREVIEW, json!({"text":NOTE})).await;
    let unrelated = submit(&f, PREVIEW, json!({"text":"unrelated, waiting"})).await;

    let turn = closed_turn(&f.store, PROJECT, DOOMED).await.unwrap();
    assert_eq!(turn["task"]["purged"], true, "{turn}");

    // The operation that names the note is gone with its intent, and no worker can claim it.
    assert!(matches!(
        observe(&f, named).await,
        Err(Error::ResultExpired)
    ));
    let left: (bool, String) = sqlx::query_as(
        "SELECT o.intent IS NULL AND o.intent_payload_id IS NULL,j.state
         FROM checklist.operations o JOIN checklist.worker_jobs j ON j.target_id=o.id::text
         WHERE o.id=$1",
    )
    .bind(named)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(left, (true, "complete".into()));

    // What the running one has read may be removed now, so it cannot publish.
    let overtaken = finish(&f, &started).await;
    assert!(matches!(overtaken, Err(Error::Interrupted)));
    assert_eq!(
        observe(&f, running).await.unwrap().state,
        OperationState::Queued
    );
    for id in [unrelated, running] {
        assert_finishes(&f, id).await;
    }
}

/// Only a preview may be ended. Any other open operation that names a record keeps its ticket.
#[tokio::test]
async fn an_open_write_keeps_the_ticket_that_it_names() {
    let f = doomed_fixture().await;
    let write = submit(&f, "task_archive", json!({"task_id":DOOMED})).await;
    let turn = closed_turn(&f.store, PROJECT, DOOMED).await.unwrap();
    assert_eq!(turn["reason"], "PURGE_RECEIPT_PROTECTED", "{turn}");
    assert_finishes(&f, write).await;
}

/// A store with one ticket that is due for its purge, and one note on it.
async fn doomed_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    sqlx::raw_sql(include_str!("pass43_cl886.sql"))
        .execute(&f.pool)
        .await
        .unwrap();
    f
}

async fn submit(f: &Fixture, method: &str, intent: Value) -> Uuid {
    let token = &f.owner.access_token;
    let proof = f.service.mint(token, Audience::Owner).await.unwrap();
    let wire_id = proof.command_id.to_string();
    let command = Command {
        caller: CALLER,
        scope: SCOPE,
        method,
        wire_id: &wire_id,
        proof: Some(proof.proof()),
        digest: CommandDigest::from_normalized(method, Some(PROJECT), &intent).unwrap(),
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    let receipt = f
        .store
        .submit(&command, &Permit, async |_| {
            let intent = ReceiptBody::Inline(intent.clone());
            Ok(TransactionWork::new(CommandOutcome::Queue { intent }))
        })
        .await
        .unwrap();
    match receipt.outcome {
        ReceiptOutcome::Operation(operation) => operation.id,
        other => panic!("expected a queued operation, got {other:?}"),
    }
}

/// Claim and start exactly `id`; the other waiting jobs step back.
async fn start(f: &Fixture, id: Uuid) -> (Lease, OperationRun) {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()
             +CASE WHEN target_id=$1 THEN interval '0' ELSE interval '1 hour' END
         WHERE kind='operation' AND state='ready'",
    )
    .bind(id.to_string())
    .execute(&f.pool)
    .await
    .unwrap();
    let lane = WorkerLane {
        kind: "operation",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let lease = f.store.claim_jobs(&lane, 1).await.unwrap().remove(0);
    assert_eq!(lease.target_id, id.to_string());
    let run = f.store.start_operation(CALLER, SCOPE, id, &lease, &Permit);
    let run = run.await.unwrap();
    (lease, run)
}

async fn finish(f: &Fixture, (lease, run): &(Lease, OperationRun)) -> Result<(), Error> {
    let done = ReceiptBody::Inline(json!({"published":true}));
    f.store
        .finish_operation((CALLER, SCOPE), run, lease, &Permit, async |_| {
            Ok(TransactionWork::new(Terminal::Success(done)))
        })
        .await
}

async fn assert_finishes(f: &Fixture, id: Uuid) {
    let started = start(f, id).await;
    finish(f, &started).await.unwrap();
    let done = observe(f, id).await.unwrap().state;
    assert!(matches!(done, OperationState::Succeeded(_)), "{done:?}");
}

async fn observe(f: &Fixture, id: Uuid) -> Result<Operation, Error> {
    f.store.operation_get(CALLER, SCOPE, id, &Permit).await
}
