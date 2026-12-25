//! CL-886: what a removal of records does to an operation that waits, and to one that runs.

use super::{restart::job_state, *};
use crate::admission::OperationRun;

/// Jobs that waited for minutes always ended, because a removal advanced the epoch between their
/// admission and their start.
#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn a_removal_while_the_operation_waits_does_not_end_it() {
    let fixture = Fixture::ordinary().await;
    let (admit, op) = queued(&fixture, METHOD).await;
    remove_records(&fixture).await;
    assert_succeeds(&fixture, &admit, op.id).await;
}

/// Its result can hold what was removed. It wrote nothing yet, so it starts again, and the caller
/// sees only a queued operation.
#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn a_removal_during_the_run_starts_the_operation_again() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (admit, op) = queued(&fixture, METHOD).await;
    // More often than a job has attempts.
    for _ in 0..5 {
        let (worker, run) = begin(&fixture, op.id).await;
        remove_records(&fixture).await;
        let refused = overtaken(&fixture, &run, &worker).await;
        error(refused, "OPERATION_INTERRUPTED");
        assert_eq!(job_state(&fixture, op.id).await, "ready");
        let read = store.operation_get(caller(1), PROJECT_SCOPE, op.id, &Policy);
        assert_eq!(read.await.unwrap().state, OperationState::Queued);
    }
    assert_succeeds(&fixture, &admit, op.id).await;
}

/// The handler of a resumable operation can commit a part of its work before it finishes, so no
/// answer may say that nothing was written. Later removals leave that answer readable.
#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn a_removal_during_a_resumable_run_leaves_its_outcome_unknown() {
    for (method, recoverable) in [("review_evidence_add", true), ("media_round_delete", false)] {
        let fixture = Fixture::ordinary().await;
        let store = &fixture.store;
        let (admit, op) = queued(&fixture, method).await;
        let worker = lease(&fixture).await;
        let run = store
            .start_resumable_operation(caller(1), PROJECT_SCOPE, op.id, &worker, &Policy)
            .await
            .unwrap();
        remove_records(&fixture).await;
        let refused = overtaken(&fixture, &run, &worker).await;
        error(refused, "OPERATION_INTERRUPTED");
        assert_eq!(job_state(&fixture, op.id).await, "complete");
        remove_records(&fixture).await;
        let id = admit.command_id.to_string();
        let read = store.command_status(caller(1), PROJECT_SCOPE, &id, &Policy);
        let read = operation(read.await.unwrap());
        let interrupted = OperationState::Interrupted(Interruption::Interrupted);
        assert_eq!(read.state, interrupted, "{method}");
        assert!(read.outcome_unknown, "{method}");
        assert_eq!(read.recoverable, recoverable, "{method}");
        // A replay starts a recoverable one again and only repeats the answer of the other.
        let request = command(&id, Some(&admit), method);
        let replay = operation(store.submit(&request, &Policy, queue).await.unwrap());
        assert_eq!(replay.state == OperationState::Queued, recoverable);
    }
}

async fn overtaken(fixture: &Fixture, run: &OperationRun, worker: &Lease) -> Result<(), Error> {
    let authority = (caller(1), PROJECT_SCOPE);
    let store = &fixture.store;
    store
        .finish_operation(authority, run, worker, &Policy, async |_| {
            panic!("a run that a removal overtook cannot publish")
        })
        .await
}

async fn queued(fixture: &Fixture, method: &str) -> (Admission, crate::admission::Operation) {
    let store = &fixture.store;
    let admit = store.mint_command(caller(1), &Policy).await.unwrap();
    let id = admit.command_id.to_string();
    let request = command(&id, Some(&admit), method);
    let queued = store.submit(&request, &Policy, queue).await.unwrap();
    (admit, operation(queued))
}

async fn assert_succeeds(fixture: &Fixture, admit: &Admission, id: Uuid) {
    let store = &fixture.store;
    let (worker, run) = begin(fixture, id).await;
    let ran = json!({"ran": true});
    let done = ReceiptBody::Inline(ran.clone());
    let authority = (caller(1), PROJECT_SCOPE);
    store
        .finish_operation(authority, &run, &worker, &Policy, async |_| {
            Ok(TransactionWork::new(Terminal::Success(done)))
        })
        .await
        .unwrap();
    let id = admit.command_id.to_string();
    let read = store.command_status(caller(1), PROJECT_SCOPE, &id, &Policy);
    let finished = OperationState::Succeeded(ReceiptBody::Inline(ran));
    assert_eq!(operation(read.await.unwrap()).state, finished);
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

async fn remove_records(fixture: &Fixture) {
    sqlx::query("UPDATE checklist.project_removal_fences SET epoch = epoch + 1")
        .execute(&fixture.pool)
        .await
        .unwrap();
}
