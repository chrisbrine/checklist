use super::*;

const REPORT: &str = "review_evidence_add";

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn expired_report_leases_settle_replayable_and_same_command_replay_readmits() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (queued_request, queued) = admit_report(&fixture).await;
    let (running_request, running) = admit_report(&fixture).await;
    let (_, fresh) = admit_report(&fixture).await;
    let _abandoned = claim(&fixture, queued).await;
    let started = claim(&fixture, running).await;
    store
        .admission
        .start_resumable_operation(caller(1), PROJECT_SCOPE, running, &started, &Policy)
        .await
        .unwrap();
    let _live = claim(&fixture, fresh).await;
    // The driver of each abandoned job stopped renewing its 30-second lease long ago.
    expire_lease(&fixture, queued, "5 minutes").await;
    expire_lease(&fixture, running, "5 minutes").await;

    assert_eq!(
        store.admission.reclaim_report_operations().await.unwrap(),
        2
    );
    assert_interrupted(&fixture, queued, false).await;
    assert_interrupted(&fixture, running, true).await;
    assert_eq!(state(&fixture, fresh).await, OperationState::Queued);
    assert_eq!(job(&fixture, fresh).await, ("leased".into(), None));
    // The old driver's lease is fenced: it can no longer publish.
    error(store.renew_job(&mut started.clone()).await, "LEASE_LOST");
    assert_eq!(
        store.admission.reclaim_report_operations().await.unwrap(),
        0
    );

    for (request, id) in [(&queued_request, queued), (&running_request, running)] {
        let replay = operation(
            store
                .submit(&request.command(), &Policy, queue)
                .await
                .unwrap(),
        );
        assert_eq!((replay.id, replay.state), (id, OperationState::Queued));
        assert_eq!(job(&fixture, id).await, ("ready".into(), None));
        let lease = claim(&fixture, id).await;
        store
            .admission
            .start_resumable_operation(caller(1), PROJECT_SCOPE, id, &lease, &Policy)
            .await
            .unwrap();
        assert_eq!(state(&fixture, id).await, OperationState::Running);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn report_reclaim_waits_for_the_replay_grace_and_startup_settles_every_ended_lease() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (_, recent) = admit_report(&fixture).await;
    let (_, deferred) = admit_report(&fixture).await;
    let (_, unrelated) = admit(&fixture, "backup_create").await;
    let _recent = claim(&fixture, recent).await;
    let lease = claim(&fixture, deferred).await;
    store.defer_job(&lease).await.unwrap();
    expire_lease(&fixture, recent, "10 seconds").await;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at = clock_timestamp() - interval '10 seconds'
         WHERE kind = 'operation'",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();

    // A same-command replay can still resume within the grace.
    assert_eq!(
        store.admission.reclaim_report_operations().await.unwrap(),
        0
    );
    assert_eq!(state(&fixture, recent).await, OperationState::Queued);
    // After a restart no previous driver remains, so the grace does not apply.
    store.restart_http_operations().await.unwrap();
    assert_interrupted(&fixture, recent, false).await;
    assert_interrupted(&fixture, deferred, false).await;
    assert_eq!(state(&fixture, unrelated).await, OperationState::Queued);
}

struct Request {
    id: String,
    admission: crate::admission::Admission,
}

impl Request {
    fn command(&self) -> Command<'_> {
        command(&self.id, Some(&self.admission), REPORT)
    }
}

async fn admit_report(fixture: &Fixture) -> (Request, Uuid) {
    admit(fixture, REPORT).await
}

async fn admit(fixture: &Fixture, method: &str) -> (Request, Uuid) {
    let admission = fixture
        .store
        .mint_command(caller(1), &Policy)
        .await
        .unwrap();
    let id = admission.command_id.to_string();
    let receipt = fixture
        .store
        .submit(&command(&id, Some(&admission), method), &Policy, queue)
        .await
        .unwrap();
    (Request { id, admission }, operation(receipt).id)
}

async fn claim(fixture: &Fixture, operation: Uuid) -> Lease {
    fixture
        .store
        .claim_exact_operation_job(operation, REPORT)
        .await
        .unwrap()
        .expect("report lease")
}

async fn expire_lease(fixture: &Fixture, operation: Uuid, age: &str) {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until = clock_timestamp() - $2::interval
         WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(operation.to_string())
    .bind(age)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn state(fixture: &Fixture, id: Uuid) -> OperationState {
    fixture
        .store
        .operation_get(caller(1), PROJECT_SCOPE, id, &Policy)
        .await
        .unwrap()
        .state
}

async fn job(fixture: &Fixture, operation: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT state, last_error_code FROM checklist.worker_jobs
         WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(operation.to_string())
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}

async fn assert_interrupted(fixture: &Fixture, id: Uuid, outcome_unknown: bool) {
    let settled = fixture
        .store
        .operation_get(caller(1), PROJECT_SCOPE, id, &Policy)
        .await
        .unwrap();
    assert_eq!(
        settled.state,
        OperationState::Interrupted(Interruption::Interrupted)
    );
    assert!(settled.recoverable);
    assert_eq!(settled.outcome_unknown, outcome_unknown);
    let (state, code) = job(fixture, id).await;
    assert_eq!(state, "suspended");
    assert!(matches!(
        code.as_deref(),
        Some("OPERATION_LEASE_EXPIRED" | "OPERATION_INTERRUPTED")
    ));
}
