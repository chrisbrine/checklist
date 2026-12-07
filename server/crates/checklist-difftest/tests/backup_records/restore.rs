use super::*;
use checklist_store_records_service::backup_records as record_service;

pub(super) async fn restore_and_retention(f: &Fixture, service: &BackupRecords) -> (Value, Value) {
    let (old, digest) = backup(f, service, 50).await;
    let (newest, newest_digest) = backup(f, service, 49).await;
    let (original_ordinal, old_operation) =
        assert_durable_backup(f, service, &old, &newest, digest).await;
    let (newest_kept, pin_kept, before_hold) = review_pin(f, service, &old, &newest).await;
    let outcome = submit_verified_preview(f, service, &old, &newest).await;
    let (hold_kept, observed) =
        finish_verified_preview(f, outcome, &old, digest, before_hold).await;
    assert_rehearsal_projection(f, service, &old, &observed).await;
    let changed = refuse_changed_manifest(f, service, &old, newest_digest).await;
    let (restored, isolated) = restore_backup(f, service, &old, digest).await;
    assert_pruned_backup(f, service, &old, before_hold, original_ordinal).await;
    assert_unsupported_upload(f, service, digest).await;
    assert_mismatched_target(f, service, &old, &newest, newest_digest).await;
    error_code(
        f.store
            .operation_get(owner(), Scope::Installation, old_operation, &Runner)
            .await,
        "COMMAND_RESULT_EXPIRED",
    );

    (
        json!({"newest_kept":newest_kept,"owner_pin_kept":pin_kept,"restore_hold_kept":hold_kept}),
        json!({"preview_state":observed["state"],"project_count":observed["project_count"],
         "projects":[{"id":{"$ref":"source-project"},"name":observed["projects"][0]["name"],"archived":observed["projects"][0]["archived"]}],
         "unavailable":[{"authority":{"$ref":"source-project-icon"},"reason":observed["unavailable"][0]["reason"]}],
         "digest_bound":restored["manifest_sha256"]==json!(digest),
         "changed_digest":changed,"status":restored["status"],"isolated_incarnation":isolated!=f.store.identity().incarnation,
         "existing_store_preserved":restored["existing_store_preserved"],"dispatch":restored["dispatch"]}),
    )
}

async fn assert_rehearsal_projection(
    f: &Fixture,
    service: &BackupRecords,
    id: &str,
    observed: &Value,
) {
    let token = &f.owner.access_token;
    let status = service.storage_status(token).await.unwrap();
    assert_eq!(
        status["last_verified_rehearsal"],
        json!({
            "backup_id":id,"status":"verified","verified_at":observed["verified_at"]
        })
    );
    // Preview the restored installation within the fixture transaction. The
    // signed receipt remains in the incarnation that actually admitted it.
    let mut restored = f.pool.begin().await.unwrap();
    sqlx::query("UPDATE checklist.installation SET incarnation=$1")
        .bind(Uuid::new_v4())
        .execute(&mut *restored)
        .await
        .unwrap();
    let status = records::attention::status(&mut restored, OWNER_ID)
        .await
        .unwrap();
    assert!(status.get("last_verified_rehearsal").is_none());
    restored.rollback().await.unwrap();
}

async fn assert_durable_backup(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    newest: &str,
    digest: Digest,
) -> (i64, Uuid) {
    let receipt = api::receipt(service, &f.owner.access_token, old)
        .await
        .unwrap();
    assert_eq!(receipt["manifest_sha256"], json!(digest));
    assert!(receipt.get("key").is_none() && receipt.get("path").is_none());
    // Automatic prune jobs are durable and independent of backup receipts.
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.worker_jobs
        WHERE kind=$1 AND target_id=ANY($2) AND state='ready'",
    )
    .bind(records::RETENTION_JOB_KIND)
    .bind([old, newest])
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(jobs, 2);
    let original_ordinal: i64 = sqlx::query_scalar(
        "SELECT cleanup_proof_order FROM checklist.backup_generations WHERE id=$1",
    )
    .bind(old)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.commands c SET replay_until=clock_timestamp()-interval '1 day'
         FROM checklist.backup_generations g WHERE g.id=$1
           AND (c.principal,c.command_id)=(g.receipt_principal,g.receipt_command_id)",
    )
    .bind(old)
    .execute(&f.pool)
    .await
    .unwrap();
    let old_operation: Uuid = old.parse().unwrap();
    assert!(matches!(
        state(f, old_operation).await,
        OperationState::Succeeded(_)
    ));
    (original_ordinal, old_operation)
}

async fn review_pin(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    newest: &str,
) -> (bool, bool, Digest) {
    complete(
        submit(
            f,
            service,
            Method::RetentionSet,
            json!({"backup_keep_count":1}),
        )
        .await,
    );
    complete(
        submit(
            f,
            service,
            Method::Pin,
            json!({"backup_id":old,"pinned":true}),
        )
        .await,
    );
    let reviewed = preview(f).await;
    let newest_kept = kept(&reviewed, newest, "newest");
    let pin_kept = kept(&reviewed, old, "owner_pinned");
    complete(
        submit(
            f,
            service,
            Method::Pin,
            json!({"backup_id":old,"pinned":false}),
        )
        .await,
    );
    let before_hold: Digest =
        serde_json::from_value(preview(f).await["preview_sha256"].clone()).unwrap();
    (newest_kept, pin_kept, before_hold)
}

async fn submit_verified_preview(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    newest: &str,
) -> ReceiptOutcome {
    let args = json!({"backup_id":old});
    let signed = sign_command(f, "restore_preview", None, &args).await;
    error_code(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RestorePreview,
            &json!({"backup_id":newest}),
            signed.mutation(),
        )
        .await,
        "OWNER_PROOF_REFUSED",
    );
    error_code(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RestorePreview,
            &args,
            Mutation {
                signature: None,
                ..signed.mutation()
            },
        )
        .await,
        // docs/server/api.md: fresh invalid owner proof refuses before admission.
        "OWNER_PROOF_REFUSED",
    );
    assert!(
        api::decode_arguments(
            Method::RestorePreview,
            br#"{"backup_id":"x","backup_id":"y"}"#
        )
        .is_err()
    );
    assert!(api::decode_arguments(Method::RestoreCreate, br#"{"path":"/synthetic"}"#).is_err());

    api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::RestorePreview,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap()
    .outcome
}

async fn finish_verified_preview(
    f: &Fixture,
    outcome: ReceiptOutcome,
    old: &str,
    digest: Digest,
    before_hold: Digest,
) -> (bool, Value) {
    let (id, lease, run) = start(f, outcome).await;
    let hold_kept = assert_preview_protects_source(f, &run, &lease, old, before_hold).await;
    f.store
        .finish_operation(
            (owner(), Scope::Installation),
            &run,
            &lease,
            &Runner,
            async |db| {
                record_service::finish_restore(
                    db,
                    &run,
                    &lease,
                    &VerifiedRestore {
                        source: RestoreSource::BackupId(old.to_owned()),
                        manifest_sha256: digest,
                        result: RestoreResult::Preview(PreviewSummary {
                            schema: 5,
                            store_id: f.store.identity().server_id,
                            captured_at: None,
                            verified_at: OffsetDateTime::UNIX_EPOCH,
                            record_families: [("project".into(), 1)].into(),
                            project_count: 1,
                            projects: vec![PreviewProject {
                                id: PROJECT.into(),
                                name: "Synthetic backup".into(),
                                archived: false,
                            }],
                            managed_files: 0,
                            managed_bytes: 0,
                            unavailable_count: 1,
                            unavailable: vec![UnavailableContent {
                                authority: format!("project:{PROJECT}:icon"),
                                reason: "outside_store_root".into(),
                            }],
                            external_reference_count: 0,
                        }),
                    },
                )
                .await
            },
        )
        .await
        .unwrap();
    let observed = assert_restore_preview_receipt(f, id, old, digest).await;
    (hold_kept, observed)
}

async fn refuse_changed_manifest(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    newest_digest: Digest,
) -> String {
    let outcome = submit(
        f,
        service,
        Method::RestoreCreate,
        json!({"backup_id":old,"manifest_sha256":newest_digest}),
    )
    .await;
    let ReceiptOutcome::Terminal(Terminal::Failure { code: changed, .. }) = outcome else {
        panic!("expected refusal");
    };
    changed
}

async fn restore_backup(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    digest: Digest,
) -> (Value, Uuid) {
    let outcome = submit(
        f,
        service,
        Method::RestoreCreate,
        json!({"backup_id":old,"manifest_sha256":digest}),
    )
    .await;
    let (id, lease, run) = start(f, outcome).await;
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        record_service::begin_restore(&mut tx, &run, &lease)
            .await
            .unwrap()
            .is_ok()
    );
    tx.commit().await.unwrap();
    let isolated = Uuid::new_v4();
    let target = Uuid::new_v4();
    f.store
        .finish_operation(
            (owner(), Scope::Installation),
            &run,
            &lease,
            &Runner,
            async |db| {
                record_service::finish_restore(
                    db,
                    &run,
                    &lease,
                    &VerifiedRestore {
                        source: RestoreSource::BackupId(old.to_owned()),
                        manifest_sha256: digest,
                        result: RestoreResult::Created {
                            restore_id: target,
                            store_incarnation: isolated,
                        },
                    },
                )
                .await
            },
        )
        .await
        .unwrap();
    let OperationState::Succeeded(ReceiptBody::Inline(restored)) = state(f, id).await else {
        panic!("expected restore");
    };
    assert_eq!(
        restored,
        json!({"status":"complete","restore_id":target,"backup_id":old,"manifest_sha256":digest,
            "store_incarnation":isolated,"existing_store_preserved":true,"dispatch":"quarantined"})
    );
    (restored, isolated)
}

async fn assert_pruned_backup(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    before_hold: Digest,
    original_ordinal: i64,
) {
    let mut tx = f.pool.begin().await.unwrap();
    let mut retirements = records::admit_prune(&mut tx, Selection::Complete, before_hold)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(retirements.len(), 1);
    assert_eq!(retirements[0].backup_id, old);
    error_code(
        api::receipt(service, &f.owner.access_token, old).await,
        "NOT_FOUND",
    );
    let retirement = retirements.pop().unwrap();
    let outcome = submit(f, service, Method::RestorePreview, json!({"backup_id":old})).await;
    assert!(
        matches!(outcome, ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) if code=="BACKUP_INCOMPLETE")
    );
    assert_retired_backup_redacted(f, old, original_ordinal, retirement).await;
}

async fn assert_unsupported_upload(f: &Fixture, service: &BackupRecords, digest: Digest) {
    let staged_upload_id = Uuid::new_v4();
    let args = json!({"staged_upload_id":staged_upload_id,"manifest_sha256":digest});
    let signed = sign_command(f, "restore_create", None, &args).await;
    error_code(
        api::submit(
            service,
            &f.owner.access_token,
            None,
            Method::RestoreCreate,
            &json!({"staged_upload_id":Uuid::new_v4(),"manifest_sha256":digest}),
            signed.mutation(),
        )
        .await,
        "OWNER_PROOF_REFUSED",
    );
    let refusal = api::submit(
        service,
        &f.owner.access_token,
        None,
        Method::RestoreCreate,
        &args,
        signed.mutation(),
    )
    .await
    .unwrap()
    .outcome;
    assert!(
        matches!(refusal, ReceiptOutcome::Terminal(Terminal::Failure { code, .. })
        if code == "RESTORE_SOURCE_UNSUPPORTED")
    );
}

async fn assert_mismatched_target(
    f: &Fixture,
    service: &BackupRecords,
    old: &str,
    newest: &str,
    newest_digest: Digest,
) {
    let outcome = submit(
        f,
        service,
        Method::RestoreCreate,
        json!({"backup_id":newest,"manifest_sha256":newest_digest}),
    )
    .await;
    let (id, lease, run) = start(f, outcome).await;
    let mut tx = f.pool.begin().await.unwrap();
    let selected = record_service::begin_restore(&mut tx, &run, &lease)
        .await
        .unwrap()
        .ok()
        .unwrap();
    assert_eq!(selected.source, RestoreSource::BackupId(newest.to_owned()));
    tx.commit().await.unwrap();
    f.store
        .finish_operation(
            (owner(), Scope::Installation),
            &run,
            &lease,
            &Runner,
            async |db| {
                record_service::finish_restore(
                    db,
                    &run,
                    &lease,
                    &VerifiedRestore {
                        source: RestoreSource::BackupId(old.to_owned()),
                        manifest_sha256: newest_digest,
                        result: RestoreResult::Created {
                            restore_id: Uuid::new_v4(),
                            store_incarnation: Uuid::new_v4(),
                        },
                    },
                )
                .await
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(state(f,id).await, OperationState::Failed(Terminal::Failure { code,.. })
        if code=="RESTORE_TARGET_MISMATCH")
    );
}

async fn assert_preview_protects_source(
    f: &Fixture,
    run: &OperationRun,
    lease: &Lease,
    old: &str,
    before_hold: Digest,
) -> bool {
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        record_service::begin_restore(&mut tx, run, lease)
            .await
            .unwrap()
            .is_ok()
    );
    tx.commit().await.unwrap();
    let hold_kept = kept(&preview(f).await, old, "in_use");
    let mut tx = f.pool.begin().await.unwrap();
    assert!(
        records::admit_prune(&mut tx, Selection::Complete, before_hold)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    hold_kept
}

async fn assert_restore_preview_receipt(f: &Fixture, id: Uuid, old: &str, digest: Digest) -> Value {
    let OperationState::Succeeded(ReceiptBody::Inline(observed)) = state(f, id).await else {
        panic!("expected preview");
    };
    assert_eq!(
        observed,
        json!({"state":"complete","backup_id":old,"manifest_sha256":digest,"schema":5,
            "store_id":f.store.identity().server_id,"record_families":{"project":1},
            "captured_at":null,"verified_at":"1970-01-01T00:00:00Z","managed_files":0,"managed_bytes":0,
            "unavailable_count":1,"unavailable":[{"authority":format!("project:{PROJECT}:icon"),"reason":"outside_store_root"}],
            "projects":[{"id":PROJECT,"name":"Synthetic backup","archived":false}],"project_count":1,
            "external_reference_count":0,"existing_store_preserved":true,
            "authority":"new_incarnation_recovery_required"})
    );
    observed
}

async fn assert_retired_backup_redacted(
    f: &Fixture,
    old: &str,
    original_ordinal: i64,
    retirement: records::Retirement,
) {
    let mut tx = f.pool.begin().await.unwrap();
    assert!(records::retiring(&mut tx, old).await.unwrap().is_some());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM checklist.cleanup_backup_generations WHERE id=$1"
        )
        .bind(old)
        .fetch_one(&mut *tx)
        .await
        .unwrap(),
        0
    );
    records::finish_retirement(&mut tx, &retirement)
        .await
        .unwrap();
    records::finish_retirement(&mut tx, &retirement)
        .await
        .unwrap();
    let (retired, ordinal, redacted): (String, i64, bool) = sqlx::query_as("SELECT state,cleanup_proof_order,
        manifest_object IS NULL AND NOT (retirement ? 'manifest') FROM checklist.backup_generations WHERE id=$1")
        .bind(old).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(retired, "retired");
    assert_eq!(ordinal, original_ordinal);
    assert!(redacted);
    tx.commit().await.unwrap();
}
