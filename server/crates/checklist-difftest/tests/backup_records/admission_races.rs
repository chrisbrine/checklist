use super::*;
use checklist_store_records_service::backup_records as record_service;
use checklist_store_runtime::base::fixture::admission;

async fn poll_advisory_lock(f: &Fixture, pid: i32) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE pid=$1 AND locktype='advisory' AND NOT granted)",
        ).bind(pid).fetch_one(&f.pool).await.unwrap();
        if waiting { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

async fn wait_for_advisory_lock(f: &Fixture, pid: i32) {
    timeout(std::time::Duration::from_secs(5), poll_advisory_lock(f, pid)).await
        .expect("other transaction must wait at the backup fence");
}

pub(crate) async fn backup_publication_and_prune_share_the_fence() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, _) = backup(&f, &service, 50).await;
    let old_lease = f
        .store
        .claim_jobs(
            &WorkerLane {
                kind: records::RETENTION_JOB_KIND,
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(old_lease.target_id, old);
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    let selection = Selection::Automatic(old.parse().unwrap());
    let published_first = publish_before_prune(&f, &service, selection).await;
    let published_second = prune_before_publication(&f, &service, selection).await;
    assert_automatic_prune_replanned(
        &f,
        selection,
        &old,
        old_lease,
        [published_first, published_second],
    )
    .await;
}

pub(super) fn kept(value: &Value, backup: &str, reason: &str) -> bool {
    value["snapshots"].as_array().unwrap().iter().any(|row| {
        row["backup_id"] == backup
            && row["keep_reasons"]
                .as_array()
                .unwrap()
                .contains(&json!(reason))
    })
}

pub(crate) async fn accepted_restore_protects_source_before_claim() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let (old, digest) = backup(&f, &service, 50).await;
    backup(&f, &service, 49).await;
    complete(
        submit(
            &f,
            &service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    let reviewed: Digest =
        serde_json::from_value(preview(&f).await["preview_sha256"].clone()).unwrap();
    let args = json!({"backup_id":old,"manifest_sha256":digest});
    let admitted = submit(&f, &service, Method::RestoreCreate, args.clone()).await;
    let ReceiptOutcome::Operation(operation) = admitted else {
        panic!("expected queued restore")
    };
    assert!(
        kept(&preview(&f).await, &old, "in_use"),
        "a queued restore must hold its source"
    );
    assert_stale_prune_refused(&f, reviewed).await;
    assert_source_protection_until_release(&f, operation.id, &old, reviewed).await;
    assert_pruned_restore_refused(&f, &service, args).await;
}

pub(crate) async fn interrupted_restore_replay_is_receipt_only() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    replay_after_interruption(&f, &service, Method::RestoreCreate, false).await;
    replay_after_interruption(&f, &service, Method::RestorePreview, true).await;
}

async fn replay_after_interruption(
    f: &Fixture,
    service: &BackupRecords,
    method: Method,
    reclaim: bool,
) {
    let (backup_id, digest) = backup(f, service, 50).await;
    let args = if method == Method::RestorePreview {
        json!({"backup_id":backup_id})
    } else {
        json!({"backup_id":backup_id,"manifest_sha256":digest})
    };
    let signed = sign_command(f, method.name(), None, &args).await;
    let envelope = f
        .service
        .owner_challenge(
            &f.owner.access_token,
            method.name(),
            None,
            signed.mutation().command_id.parse().unwrap(),
            command_digest(method.name(), None, &args),
        )
        .await
        .unwrap()
        .envelope;
    let fresh = OwnerHeaders {
        device_id: f.owner.issuer_id.clone(),
        challenge_id: envelope.challenge_id,
        signature: f.owner_key.sign(&envelope),
    };
    let view = async |headers| {
        let mutation = Mutation {
            signature: Some(headers),
            ..signed.mutation()
        };
        api::submit(
            service,
            &f.owner.access_token,
            None,
            method,
            &args,
            mutation,
        )
        .await
    };
    let admitted = view(&signed.headers).await.unwrap().outcome;
    let ReceiptOutcome::Operation(queued) = &admitted else {
        panic!("operation")
    };
    assert_eq!(view(&fresh).await.unwrap().outcome, admitted);
    assert_eq!(view(&signed.headers).await.unwrap().outcome, admitted);
    let operation = queued.id;
    start(f, admitted).await;
    interrupt_restore(f, operation, reclaim).await;
    assert_interrupted_restore(f, operation, [&fresh, &signed.headers], view).await;
}

async fn publish_before_prune(f: &Fixture, service: &BackupRecords, selection: Selection) -> Uuid {
    let reviewed: Digest =
        serde_json::from_value(preview_selection(f, selection).await["preview_sha256"].clone())
            .unwrap();

    let Capture {
        operation: published_first,
        lease,
        run,
        verified,
    } = stage_backup(f, service, 49).await;
    let (staged, wait_staged) = oneshot::channel();
    let (commit, wait_commit) = oneshot::channel();
    let publish = f.store.finish_operation(
        (owner(), Scope::Installation),
        &run,
        &lease,
        &Runner,
        async |db| {
            let result =
                record_service::publish_verified_backup(db, published_first, verified).await?;
            staged.send(()).unwrap();
            wait_commit.await.unwrap();
            Ok(result)
        },
    );
    let prune = async {
        wait_staged.await.unwrap();
        let mut tx = f.pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let (result, ()) =
            tokio::join!(records::admit_prune(&mut tx, selection, reviewed), async {
                wait_for_advisory_lock(f, pid).await;
                commit.send(()).unwrap();
            },);
        assert_eq!(result.err().unwrap().code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
        tx.commit().await.unwrap();
    };
    let (published, ()) = tokio::join!(publish, prune);
    published.unwrap();
    published_first
}

async fn prune_before_publication(
    f: &Fixture,
    service: &BackupRecords,
    selection: Selection,
) -> Uuid {
    let reviewed: Digest =
        serde_json::from_value(preview_selection(f, selection).await["preview_sha256"].clone())
            .unwrap();
    let Capture {
        operation: published_second,
        lease,
        run,
        verified,
    } = stage_backup(f, service, 48).await;
    let mut tx = f.pool.begin().await.unwrap();
    assert_eq!(
        records::admit_prune(&mut tx, selection, reviewed)
            .await
            .err()
            .unwrap()
            .code(),
        "BACKUP_CAPTURE_ACTIVE",
    );
    let (started, wait_started) = oneshot::channel();
    let publish = f.store.finish_operation(
        (owner(), Scope::Installation),
        &run,
        &lease,
        &Runner,
        async |db| {
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *db)
                .await?;
            started.send(pid).unwrap();
            record_service::publish_verified_backup(db, published_second, verified).await
        },
    );
    let (published, ()) = tokio::join!(publish, async {
        wait_for_advisory_lock(f, wait_started.await.unwrap()).await;
        tx.commit().await.unwrap();
    });
    published.unwrap();
    published_second
}

async fn assert_source_protection_until_release(
    f: &Fixture,
    operation: Uuid,
    old: &str,
    reviewed: Digest,
) {
    let mut tx = f.pool.begin().await.unwrap();
    record_service::release_restore_hold(&mut tx, operation)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        kept(&preview(f).await, old, "in_use"),
        "a queued operation cannot release its source"
    );
    admission(&f.store).restart_operations().await.unwrap();
    assert!(
        kept(&preview(f).await, old, "in_use"),
        "interruption is not byte reconciliation"
    );
    let mut tx = f.pool.begin().await.unwrap();
    record_service::release_restore_hold(&mut tx, operation)
        .await
        .unwrap();
    let admitted = records::admit_prune(&mut tx, Selection::Complete, reviewed)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].backup_id, old);
    tx.commit().await.unwrap();
}

async fn interrupt_restore(f: &Fixture, operation: Uuid, reclaim: bool) {
    if reclaim {
        sqlx::query(
            "UPDATE checklist.worker_jobs SET lease_until=statement_timestamp()
                     WHERE kind='operation' AND target_id=$1",
        )
        .bind(operation.to_string())
        .execute(&f.pool)
        .await
        .unwrap();
        let lease = f
            .store
            .claim_jobs(
                &WorkerLane {
                    kind: "operation",
                    machine_id: None,
                    owner: Uuid::new_v4(),
                },
                1,
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert!(matches!(
            f.store
                .start_operation(owner(), Scope::Installation, operation, &lease, &Runner)
                .await,
            Err(Error::EffectRequiresReconciliation)
        ));
    } else {
        admission(&f.store).restart_operations().await.unwrap();
    }
}

async fn assert_interrupted_restore<'a>(
    f: &Fixture,
    operation: Uuid,
    headers: [&'a OwnerHeaders; 2],
    view: impl AsyncFn(
        &'a OwnerHeaders,
    )
        -> Result<checklist_store_admission::Receipt, checklist_store_core::AuthError>,
) {
    let (revision, terminal_at): (i64, OffsetDateTime) =
        sqlx::query_as("SELECT revision::bigint,terminal_at FROM checklist.operations WHERE id=$1")
            .bind(operation)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    for headers in headers {
        let ReceiptOutcome::Operation(interrupted) = view(headers).await.unwrap().outcome else {
            panic!("expected original operation");
        };
        assert_eq!(interrupted.id, operation);
        assert_eq!(interrupted.revision, revision);
        assert!(!interrupted.recoverable);
        assert!(interrupted.outcome_unknown);
        assert_eq!(
            interrupted.state,
            OperationState::Interrupted(Interruption::Interrupted)
        );
    }
    assert_eq!(
        terminal_at,
        sqlx::query_scalar::<_, OffsetDateTime>(
            "SELECT terminal_at FROM checklist.operations WHERE id=$1",
        )
        .bind(operation)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    );
    let pending = f
        .store
        .claim_jobs(
            &WorkerLane {
                kind: "operation",
                machine_id: None,
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap();
    assert!(pending.is_empty());
}

async fn assert_automatic_prune_replanned(
    f: &Fixture,
    selection: Selection,
    old: &str,
    old_lease: Lease,
    published: [Uuid; 2],
) {
    let [published_first, published_second] = published;
    let reviewed =
        serde_json::from_value(preview_selection(f, selection).await["preview_sha256"].clone())
            .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    let admitted = records::admit_prune(&mut tx, selection, reviewed)
        .await
        .unwrap();
    assert_eq!(admitted.len(), 2);
    assert_eq!(admitted[0].backup_id, published_first.to_string());
    assert_eq!(admitted[1].backup_id, old);
    tx.commit().await.unwrap();
    f.store.complete_job(&old_lease).await.unwrap();
    let newer: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.worker_jobs WHERE kind=$1 AND target_id=ANY($2) AND state='ready'",
    ).bind(records::RETENTION_JOB_KIND).bind([published_first.to_string(), published_second.to_string()])
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(newer, 2);
}

async fn assert_stale_prune_refused(f: &Fixture, reviewed: Digest) {
    let mut tx = f.pool.begin().await.unwrap();
    let failure = records::admit_prune(&mut tx, Selection::Complete, reviewed)
        .await
        .err()
        .expect("stale prune refused");
    assert_eq!(failure.code(), "BACKUP_PRUNE_PREVIEW_CHANGED");
    tx.commit().await.unwrap();
}

async fn assert_pruned_restore_refused(f: &Fixture, service: &BackupRecords, args: Value) {
    assert!(matches!(
        submit(f, service, Method::RestoreCreate, args).await,
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code == "BACKUP_INCOMPLETE"
    ));
}
