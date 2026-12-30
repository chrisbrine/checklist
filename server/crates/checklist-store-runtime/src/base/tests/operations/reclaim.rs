use super::*;

const REPORT: &str = "review_evidence_add";
const BATCH: &str = "batch_review_record";
const UPLOAD_METHODS: [&str; 2] = ["attachment_add", "upload_commit"];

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
        store.admission.reclaim_request_operations().await.unwrap(),
        2
    );
    assert_interrupted(&fixture, queued, false).await;
    assert_interrupted(&fixture, running, true).await;
    assert_eq!(state(&fixture, fresh).await, OperationState::Queued);
    assert_eq!(job(&fixture, fresh).await, ("leased".into(), None));
    // The old driver's lease is fenced: it can no longer publish.
    error(store.renew_job(&mut started.clone()).await, "LEASE_LOST");
    assert_eq!(
        store.admission.reclaim_request_operations().await.unwrap(),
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
        store.admission.reclaim_request_operations().await.unwrap(),
        0
    );
    assert_eq!(state(&fixture, recent).await, OperationState::Queued);
    // After a restart no previous driver remains, so the grace does not apply.
    store.restart_http_operations().await.unwrap();
    assert_interrupted(&fixture, recent, false).await;
    assert_interrupted(&fixture, deferred, false).await;
    assert_eq!(state(&fixture, unrelated).await, OperationState::Queued);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn stopped_batch_verdicts_and_unleased_reports_settle_and_startup_reclaims_batches() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let (request, abandoned) = admit(&fixture, BATCH).await;
    let (_, unleased) = admit(&fixture, BATCH).await;
    let (_, unleased_report) = admit_report(&fixture).await;
    let (_, live) = admit(&fixture, BATCH).await;
    let (_, at_restart) = admit(&fixture, BATCH).await;
    let started = claim_method(&fixture, abandoned, BATCH).await;
    store
        .admission
        .start_resumable_operation(caller(1), PROJECT_SCOPE, abandoned, &started, &Policy)
        .await
        .unwrap();
    let _live = claim_method(&fixture, live, BATCH).await;
    let _ended = claim_method(&fixture, at_restart, BATCH).await;
    expire_lease(&fixture, abandoned, "5 minutes").await;
    // These requests ended between admission and their first lease.
    age_job(&fixture, unleased, "5 minutes").await;
    age_job(&fixture, unleased_report, "5 minutes").await;

    assert_eq!(
        store.admission.reclaim_request_operations().await.unwrap(),
        3
    );
    assert_interrupted(&fixture, abandoned, true).await;
    assert_interrupted(&fixture, unleased, false).await;
    assert_interrupted(&fixture, unleased_report, false).await;
    assert_eq!(job(&fixture, live).await, ("leased".into(), None));
    error(store.renew_job(&mut started.clone()).await, "LEASE_LOST");
    let replay = operation(
        store
            .submit(&request.command(), &Policy, queue)
            .await
            .unwrap(),
    );
    assert_eq!(
        (replay.id, replay.state),
        (abandoned, OperationState::Queued)
    );
    let lease = claim_method(&fixture, abandoned, BATCH).await;
    store
        .admission
        .start_resumable_operation(caller(1), PROJECT_SCOPE, abandoned, &lease, &Policy)
        .await
        .unwrap();
    // Startup used to skip batch verdicts; it now settles every ended lease at once.
    expire_lease(&fixture, at_restart, "1 second").await;
    store.restart_http_operations().await.unwrap();
    assert_interrupted(&fixture, at_restart, false).await;
    assert_eq!(state(&fixture, live).await, OperationState::Queued);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn stopped_upload_commit_drives_settle_after_the_drive_grace() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    for method in UPLOAD_METHODS {
        let (request, queued) = admit(&fixture, method).await;
        let (_, running) = admit(&fixture, method).await;
        let (_, driving) = admit(&fixture, method).await;
        start_upload_drive(&fixture, running).await;
        start_upload_drive(&fixture, driving).await;
        // Upload commits never lease their job; each drive stamps available_at.
        age_job(&fixture, queued, "6 minutes").await;
        age_job(&fixture, running, "6 minutes").await;
        age_job(&fixture, driving, "4 minutes").await;

        assert_eq!(
            store.admission.reclaim_request_operations().await.unwrap(),
            2,
            "{method}"
        );
        assert_interrupted(&fixture, queued, false).await;
        assert_interrupted(&fixture, running, true).await;
        assert_eq!(state(&fixture, driving).await, OperationState::Running);
        assert_eq!(job(&fixture, driving).await, ("ready".into(), None));
        let replay = operation(
            store
                .submit(&request.command(), &Policy, queue)
                .await
                .unwrap(),
        );
        assert_eq!((replay.id, replay.state), (queued, OperationState::Queued));
        assert_eq!(job(&fixture, queued).await, ("ready".into(), None));
    }
}

struct Request {
    id: String,
    admission: crate::admission::Admission,
    method: &'static str,
}

impl Request {
    fn command(&self) -> Command<'_> {
        command(&self.id, Some(&self.admission), self.method)
    }
}

async fn admit_report(fixture: &Fixture) -> (Request, Uuid) {
    admit(fixture, REPORT).await
}

async fn admit(fixture: &Fixture, method: &'static str) -> (Request, Uuid) {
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
    (
        Request {
            id,
            admission,
            method,
        },
        operation(receipt).id,
    )
}

async fn claim(fixture: &Fixture, operation: Uuid) -> Lease {
    claim_method(fixture, operation, REPORT).await
}

async fn claim_method(fixture: &Fixture, operation: Uuid, method: &'static str) -> Lease {
    fixture
        .store
        .claim_exact_operation_job(operation, method)
        .await
        .unwrap()
        .expect("request lease")
}

/// The job was queued, deferred or last driven this long ago.
async fn age_job(fixture: &Fixture, operation: Uuid, age: &str) {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at = clock_timestamp() - $2::interval
         WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(operation.to_string())
    .bind(age)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

/// The object service starts an upload commit drive outside this store.
async fn start_upload_drive(fixture: &Fixture, operation: Uuid) {
    sqlx::query(
        "UPDATE checklist.operations SET state = 'running', revision = revision + 1,
             started_at = clock_timestamp() WHERE id = $1 AND state = 'queued'",
    )
    .bind(operation)
    .execute(&fixture.pool)
    .await
    .unwrap();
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
