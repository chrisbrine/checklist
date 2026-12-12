use super::super::*;
use super::backup_worker;
use checklist_api_registry::registry::private_backup::BackupWorker;
use checklist_store_admission::OperationState;

fn idle_backup_worker(g: &Gear, work: &std::path::Path) -> BackupWorker {
    backup_worker(
        g,
        PathBuf::from("/bin/false"),
        &work.join("unused.conf"),
        work,
    )
}

async fn submit_owner_backup_op(
    g: &Gear,
    service: &BackupRecords,
    method: Method,
    args: serde_json::Value,
) -> Uuid {
    let proof = sign_command(&g.f, method.name(), None, &args).await;
    let accepted = backup_api::submit(
        service,
        &g.f.owner.access_token,
        None,
        method,
        &args,
        proof.mutation(),
    )
    .await
    .unwrap();
    let ReceiptOutcome::Operation(operation) = accepted.outcome else {
        panic!("expected private backup operation");
    };
    operation.id
}

async fn expire_job_lease(pool: &PgPool, operation: Uuid) {
    sqlx::query(
        "UPDATE checklist.worker_jobs
         SET lease_until = clock_timestamp() - interval '1 second'
         WHERE kind = 'operation' AND target_id = $1",
    )
    .bind(operation.to_string())
    .execute(pool)
    .await
    .unwrap();
}

async fn exhaust_remaining_claims(g: &Gear, operation: Uuid, remaining_claims: usize) {
    for _ in 0..remaining_claims {
        expire_job_lease(&g.f.pool, operation).await;
        let claimed =
            g.f.store
                .claim_private_operation(Uuid::new_v4())
                .await
                .unwrap()
                .expect("claim before exhaustion");
        assert_eq!(claimed.id(), operation);
    }
    expire_job_lease(&g.f.pool, operation).await;
    assert!(
        g.f.store
            .claim_private_operation(Uuid::new_v4())
            .await
            .unwrap()
            .is_none()
    );
}

async fn find_real_manifest_partial(gen_dir: &std::path::Path) -> PathBuf {
    let mut entries = tokio::fs::read_dir(gen_dir).await.unwrap();
    while let Some(entry) = entries.next_entry().await.unwrap() {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|value| value.strip_prefix("manifest.json.partial-"))
            .is_some_and(|suffix| Uuid::parse_str(suffix).is_ok())
        {
            return entry.path();
        }
    }
    panic!("expected real manifest.json.partial-<uuid> created before CaptureSourceMissing");
}

async fn write_partial_spools(
    gen_dir: &std::path::Path,
    db: PathBuf,
    real_manifest_partial: PathBuf,
) -> Vec<PathBuf> {
    let partial_db = gen_dir.join(format!("database.pg.partial-{}", Uuid::new_v4()));
    let partial_manifest = gen_dir.join(format!("manifest.json.partial-{}", Uuid::new_v4()));
    tokio::fs::write(&partial_db, b"partial encrypted dump")
        .await
        .unwrap();
    tokio::fs::write(&partial_manifest, b"partial encrypted manifest")
        .await
        .unwrap();
    vec![db, real_manifest_partial, partial_db, partial_manifest]
}

async fn create_worker_gen_dir(g: &Gear, prefix: &str, wedged: Uuid) -> (PathBuf, PathBuf) {
    let work = g.scratch.join(format!("{prefix}-{wedged}"));
    let gen_dir = work.join(wedged.to_string());
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .await
        .unwrap();
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&gen_dir)
        .await
        .unwrap();
    (work, gen_dir)
}

async fn stage_capturing_barrier_and_spools(
    g: &Gear,
    wedged: Uuid,
    locator: &checklist_object_operations::backend::Locator,
    payload: &[u8],
) -> (PathBuf, Vec<PathBuf>) {
    let (work, gen_dir) = create_worker_gen_dir(g, "worker-exhausted", wedged).await;
    let db = gen_dir.join("database.pg");
    let manifest = gen_dir.join("manifest.json");
    g.managed.remove(locator).await.unwrap();
    g.capture.begin(wedged).await.unwrap();
    let writer = SnapshotFixture {
        primary: g.f.pool.clone(),
        expected: 1,
    };
    let result = g
        .capture
        .materialize(
            wedged,
            CaptureFiles {
                database: &db,
                manifest: &manifest,
            },
            &writer,
        )
        .await;
    assert!(matches!(result, Err(Error::CaptureSourceMissing(_))));
    let real_manifest_partial = find_real_manifest_partial(&gen_dir).await;
    assert!(real_manifest_partial.exists());
    g.managed.upload_bytes(locator, payload).await.unwrap();
    let spools = write_partial_spools(&gen_dir, db, real_manifest_partial).await;
    assert_capturing_precondition(&g.f.pool, wedged).await;
    (work, spools)
}

async fn assert_capturing_precondition(pool: &PgPool, wedged: Uuid) {
    let id = wedged.to_string();
    let barrier: String = sqlx::query_scalar(
        "SELECT state FROM checklist.backup_capture_barriers WHERE backup_id=$1",
    )
    .bind(&id)
    .fetch_one(pool)
    .await
    .unwrap();
    let pinned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_capture_locators
         WHERE backup_id=$1 AND released_at IS NULL",
    )
    .bind(&id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(barrier, "capturing");
    assert_eq!(pinned, 1);
}

async fn assert_spools_retired(spools: &[PathBuf]) {
    for path in spools {
        assert!(!path.exists(), "spool file must retire: {}", path.display());
    }
    if let Some(dir) = spools.first().and_then(|path| path.parent()) {
        let mut remaining = tokio::fs::read_dir(dir).await.unwrap();
        assert!(
            remaining.next_entry().await.unwrap().is_none(),
            "generation scratch directory must be empty after reconciliation"
        );
    }
}

async fn assert_exhausted_reconciled(g: &Gear, wedged: Uuid, spools: &[PathBuf]) {
    assert_spools_retired(spools).await;
    let id = wedged.to_string();
    let row: (String, String, String, String, Option<String>) = sqlx::query_as(
        "SELECT o.state, j.state, b.state, g.state, g.details->>'failure_code'
         FROM checklist.operations o
         JOIN checklist.worker_jobs j ON j.kind='operation' AND j.target_id=o.id::text
         JOIN checklist.backup_capture_barriers b ON b.backup_id=o.id::text
         JOIN checklist.backup_generations g ON g.id=o.id::text
         WHERE o.id=$1",
    )
    .bind(wedged)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(
        (
            row.0.as_str(),
            row.1.as_str(),
            row.2.as_str(),
            row.3.as_str(),
            row.4.as_deref()
        ),
        (
            "failed",
            "failed",
            "aborted",
            "incomplete",
            Some("WORKER_ATTEMPTS_EXHAUSTED")
        )
    );
    let (total_locators, unreleased): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE released_at IS NULL)
         FROM checklist.backup_capture_locators WHERE backup_id=$1",
    )
    .bind(&id)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!((total_locators, unreleased), (1, 0));
    assert_exhausted_receipt_and_event(g, wedged).await;
}

async fn assert_exhausted_receipt_and_event(g: &Gear, wedged: Uuid) {
    let op =
        g.f.store
            .operation_get(owner(), Scope::Installation, wedged, &Runner)
            .await
            .unwrap();
    assert_eq!(
        op.state,
        OperationState::Failed(Terminal::Failure {
            code: "WORKER_ATTEMPTS_EXHAUSTED".into(),
            body: Some(ReceiptBody::Inline(json!({"failure_id": wedged}))),
        })
    );
    let attention_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.events WHERE kind='backup_attention_changed'",
    )
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert!(
        attention_events >= 1,
        "expected backup_attention_changed event"
    );
}

async fn submit_owner_backup_create(g: &Gear, reason: &str) -> (BackupRecords, Uuid) {
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let id = submit_owner_backup_op(g, &service, Method::Create, json!({"reason": reason})).await;
    (service, id)
}

async fn verify_subsequent_backup(g: &Gear, service: &BackupRecords) {
    let (next, lease, run) = backup_start(g, service).await;
    g.capture.begin(next).await.unwrap();
    assert_eq!(backup_finish(g, next, &lease, &run, 1).await.len(), 64);
}

pub(crate) async fn exhausted_capture_recovers_and_unblocks_next_backup() {
    let g = Gear::new().await;
    ticket(&g.f.pool, "exhausted-capture", 300).await;
    let payload = b"managed bytes after exhausted capture";
    let (_, locator) = g.object("exhausted-capture", payload).await;
    let (service, wedged) = submit_owner_backup_create(&g, "exhausted fixture").await;
    let first_claim =
        g.f.store
            .claim_private_operation(Uuid::new_v4())
            .await
            .unwrap()
            .expect("initial claim");
    assert_eq!(first_claim.id(), wedged);
    let (work, spools) = stage_capturing_barrier_and_spools(&g, wedged, &locator, payload).await;
    exhaust_remaining_claims(&g, wedged, 3).await;
    let mut worker = idle_backup_worker(&g, &work);
    assert!(worker.turn(&g.f.store).await.unwrap());
    assert_exhausted_reconciled(&g, wedged, &spools).await;
    verify_subsequent_backup(&g, &service).await;
}

async fn setup_invalid_scratch(g: &Gear, wedged: Uuid) -> (PathBuf, PathBuf) {
    let work = g.scratch.join(format!("worker-bad-scratch-{wedged}"));
    let bad_dir = work.join(wedged.to_string());
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .await
        .unwrap();
    tokio::fs::create_dir(&bad_dir).await.unwrap();
    tokio::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
    let sentinel = bad_dir.join("database.pg");
    tokio::fs::write(&sentinel, b"untouched unsafe scratch")
        .await
        .unwrap();
    (work, sentinel)
}

async fn exhaust_fenced_turns(g: &Gear, worker: &mut BackupWorker, wedged: Uuid) {
    for _ in 0..4 {
        assert!(matches!(
            worker.turn(&g.f.store).await,
            Err(StoreError::Fenced)
        ));
        expire_job_lease(&g.f.pool, wedged).await;
    }
    // Fifth turn suspends the exhausted job during claim; next turn reconciles it.
    assert!(!worker.turn(&g.f.store).await.unwrap());
    assert!(worker.turn(&g.f.store).await.unwrap());
}

async fn assert_invalid_scratch_failed(g: &Gear, wedged: Uuid, sentinel: &std::path::Path) {
    assert_eq!(
        tokio::fs::read(sentinel).await.unwrap(),
        b"untouched unsafe scratch"
    );
    let (op_state, job_state): (String, String) = sqlx::query_as(
        "SELECT o.state, j.state FROM checklist.operations o
         JOIN checklist.worker_jobs j ON j.kind='operation' AND j.target_id=o.id::text
         WHERE o.id=$1",
    )
    .bind(wedged)
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(
        (op_state.as_str(), job_state.as_str()),
        ("failed", "failed")
    );
}

async fn assert_unrelated_preview_succeeds(
    g: &Gear,
    service: &BackupRecords,
    worker: &mut BackupWorker,
) {
    let unrelated = submit_owner_backup_op(g, service, Method::IncompletePreview, json!({})).await;
    assert!(worker.turn(&g.f.store).await.unwrap());
    let preview =
        g.f.store
            .operation_get(owner(), Scope::Installation, unrelated, &Runner)
            .await
            .unwrap();
    assert!(matches!(preview.state, OperationState::Succeeded(_)));
}

pub(crate) async fn exhausted_capture_invalid_scratch_preserves_check_and_unblocks_worker() {
    let g = Gear::new().await;
    let (service, wedged) = submit_owner_backup_create(&g, "invalid scratch exhaustion").await;
    let (work, sentinel) = setup_invalid_scratch(&g, wedged).await;
    let mut worker = idle_backup_worker(&g, &work);
    exhaust_fenced_turns(&g, &mut worker, wedged).await;
    assert_invalid_scratch_failed(&g, wedged, &sentinel).await;
    assert_unrelated_preview_succeeds(&g, &service, &mut worker).await;
}

async fn setup_readonly_spool_dir(g: &Gear, wedged: Uuid) -> (PathBuf, PathBuf, Vec<PathBuf>) {
    let (work, gen_dir) = create_worker_gen_dir(g, "worker-transient", wedged).await;
    let db = gen_dir.join("database.pg");
    let manifest_partial = gen_dir.join(format!("manifest.json.partial-{}", Uuid::new_v4()));
    tokio::fs::write(&db, b"encrypted dump awaiting unlink")
        .await
        .unwrap();
    tokio::fs::write(&manifest_partial, b"encrypted manifest partial")
        .await
        .unwrap();
    tokio::fs::set_permissions(&gen_dir, std::fs::Permissions::from_mode(0o500))
        .await
        .unwrap();
    stage_blocking_scratch_dirs(&work, 65).await;
    (work, gen_dir, vec![db, manifest_partial])
}

async fn stage_blocking_scratch_dirs(work: &std::path::Path, count: u128) {
    for index in 1..=count {
        let dir = work.join(Uuid::from_u128(index).to_string());
        tokio::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .await
            .unwrap();
        tokio::fs::write(dir.join("database.pg"), b"ineligible spool")
            .await
            .unwrap();
    }
}

pub(crate) async fn exhausted_capture_transient_unlink_retries_after_terminalization() {
    let g = Gear::new().await;
    let (service, wedged) = submit_owner_backup_create(&g, "transient unlink failure").await;
    let first =
        g.f.store
            .claim_private_operation(Uuid::new_v4())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(first.id(), wedged);
    exhaust_remaining_claims(&g, wedged, 3).await;
    let (work, gen_dir, spools) = setup_readonly_spool_dir(&g, wedged).await;
    let mut worker = idle_backup_worker(&g, &work);
    assert!(worker.turn(&g.f.store).await.unwrap());
    assert!(spools.iter().all(|path| path.exists()));
    assert_unrelated_preview_succeeds(&g, &service, &mut worker).await;
    tokio::fs::set_permissions(&gen_dir, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    let mut restarted = idle_backup_worker(&g, &work);
    assert!(!restarted.turn(&g.f.store).await.unwrap());
    assert_spools_retired(&spools).await;
}
