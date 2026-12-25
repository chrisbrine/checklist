//! CL-886: what a removal of records does to an operation that waits, and to one that runs.

use super::{restart::job_state, *};
use crate::admission::OperationRun;

/// Jobs that waited for minutes always ended, because a removal advanced the epoch between their
/// admission and their start.
#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn a_removal_while_the_operation_waits_does_not_end_it() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (admit, op) = queued(&fixture).await;
    remove_records(&fixture).await;
    let (worker, run) = begin(&fixture, op.id).await;
    finish(&fixture, &run, &worker).await.unwrap();
    let id = admit.command_id.to_string();
    let finished = store.command_status(caller(1), PROJECT_SCOPE, &id, &Policy);
    assert_eq!(
        operation(finished.await.unwrap()).state,
        OperationState::Succeeded(ReceiptBody::Inline(json!({"ran": true})))
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn a_removal_during_the_run_prevents_publication_and_says_why() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (admit, op) = queued(&fixture).await;
    let id = admit.command_id.to_string();
    let (worker, run) = begin(&fixture, op.id).await;
    remove_records(&fixture).await;
    let refused = finish(&fixture, &run, &worker).await;
    error(refused, "OPERATION_INTERRUPTED");
    assert_eq!(job_state(&fixture, op.id).await, "complete");
    // Every way to read the receipt gives the same settled failure, and none runs it again.
    let read = store.operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy);
    assert_removed_during_run(read.await.unwrap());
    let status = store.command_status(caller(1), PROJECT_SCOPE, &id, &Policy);
    assert_removed_during_run(operation(status.await.unwrap()));
    let replay = command(&id, Some(&admit), METHOD);
    let replay = store.submit(&replay, &Policy, queue).await;
    assert_removed_during_run(operation(replay.unwrap()));
}

async fn queued(fixture: &Fixture) -> (Admission, crate::admission::Operation) {
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), METHOD);
    let queued = store.submit(&request, &Policy, queue).await.unwrap();
    (admit, operation(queued))
}

async fn begin(fixture: &Fixture, id: Uuid) -> (Lease, OperationRun) {
    let worker = lease(fixture).await;
    let run = fixture
        .store
        .start_operation(caller(1), PROJECT_SCOPE, id, &worker, &Policy)
        .await
        .unwrap();
    (worker, run)
}

async fn finish(fixture: &Fixture, run: &OperationRun, worker: &Lease) -> Result<(), Error> {
    let done = ReceiptBody::Inline(json!({"ran": true}));
    let authority = (caller(1), PROJECT_SCOPE);
    fixture
        .store
        .finish_operation(authority, run, worker, &Policy, async |_| {
            Ok(TransactionWork::new(Terminal::Success(done)))
        })
        .await
}

async fn remove_records(fixture: &Fixture) {
    sqlx::query("UPDATE checklist.project_removal_fences SET epoch = epoch + 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
}

fn assert_removed_during_run(operation: crate::admission::Operation) {
    assert!(!operation.recoverable && !operation.outcome_unknown);
    let OperationState::Failed(Terminal::Failure { code, body }) = operation.state else {
        panic!("expected a failure, got {:?}", operation.state);
    };
    assert_eq!(code, "OPERATION_INTERRUPTED");
    let Some(ReceiptBody::Inline(details)) = body else {
        panic!("the failure has no details");
    };
    assert_eq!(details["reason"], "records_removed_during_run");
    let next = details["next_step"].as_str().unwrap();
    assert!(next.contains("without command_id"), "{next}");
}
