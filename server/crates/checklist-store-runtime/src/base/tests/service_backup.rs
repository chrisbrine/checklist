use super::*;
use crate::production::BackupSchedule;
use checklist_domain::identity::Digest;
use checklist_store_backup_records::VerifiedBackup;
use checklist_store_records_service::backup_records::publish_verified_backup;

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn schedule_admits_one_service_backup_and_waits_after_a_failure() {
    let fixture = Fixture::ordinary().await;
    let store = &fixture.store;
    let daily = BackupSchedule::every_hours(24).unwrap();
    let first = store.service_backup(daily).await.unwrap().unwrap();
    assert_eq!(first.after_failure, None);
    // A queued backup blocks a second admission.
    assert_eq!(store.service_backup(daily).await.unwrap(), None);
    let (principal, project, kind): (String, Option<String>, String) = sqlx::query_as(
        "SELECT o.principal, o.project_id, r.details#>>'{identity,kind}'
         FROM checklist.operations o JOIN checklist.internal_receipts r
           ON r.id = 'operation-authority:' || o.id::text
         WHERE o.id = $1 AND o.method = 'backup_create' AND o.state = 'queued'",
    )
    .bind(first.operation)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        (principal.as_str(), project, kind.as_str()),
        ("service:backup-schedule", None, "setup")
    );
    // The private worker claims and runs it as the service setup caller.
    let running = store
        .claim_private_operation(Uuid::new_v4())
        .await
        .unwrap()
        .expect("scheduled backup operation");
    assert_eq!(
        (running.id(), running.method()),
        (first.operation, "backup_create")
    );
    running
        .finish(async |_| {
            Ok(TransactionWork::new(Terminal::Failure {
                code: "BACKUP_IO_ERROR".into(),
                body: None,
            }))
        })
        .await
        .unwrap();
    // A failed attempt waits one hour, then the next attempt reports it.
    assert_eq!(store.service_backup(daily).await.unwrap(), None);
    sqlx::query("UPDATE checklist.operations SET created_at = created_at - interval '61 minutes' WHERE id = $1")
        .bind(first.operation)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let retry = store.service_backup(daily).await.unwrap().unwrap();
    assert_eq!(
        retry.after_failure,
        Some((first.operation, "BACKUP_IO_ERROR".into()))
    );
    assert_ne!(retry.operation, first.operation);
}

/// Stage a synthetic capture, as the private worker leaves it before publication.
pub(super) async fn stage_capture(pool: &PgPool, operation: Uuid) -> VerifiedBackup {
    let id = operation.to_string();
    let manifest = Uuid::new_v4();
    let digest = Digest::hash(id.as_bytes());
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,
           bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$2,
           'Synthetic manifest',64,$3,'available',clock_timestamp(),clock_timestamp())",
    )
    .bind(manifest)
    .bind(format!("system/backups/{id}/manifest/{manifest}"))
    .bind(digest.as_bytes())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_generations(id,revision,state,created_at)
         VALUES($1,1,'capturing',clock_timestamp())",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.backup_capture_barriers(backup_id,state,source_head,source_snapshot_digest)
         VALUES($1,'capturing',0,$2)",
    )
    .bind(&id)
    .bind(digest.as_bytes())
    .execute(pool)
    .await
    .unwrap();
    VerifiedBackup {
        manifest_object: manifest,
        manifest_sha256: digest,
        object_count: 0,
        logical_bytes: 0,
        captured_project_ids: vec![PROJECT.into()],
        object_manifest_digest: None,
        telemetry: None,
    }
}

pub(super) async fn publish_scheduled_backup(fixture: &Fixture) -> Uuid {
    let store = &fixture.store;
    store.prepare_event_window().await.unwrap();
    let daily = BackupSchedule::every_hours(24).unwrap();
    let started = store.service_backup(daily).await.unwrap().unwrap();
    let running = store
        .claim_private_operation(Uuid::new_v4())
        .await
        .unwrap()
        .expect("scheduled backup operation");
    let verified = stage_capture(&fixture.pool, started.operation).await;
    running
        .finish(async |db| publish_verified_backup(db, started.operation, verified).await)
        .await
        .unwrap();
    started.operation
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 19"]
async fn a_published_service_backup_records_origin_service() {
    let fixture = Fixture::ordinary().await;
    let operation = publish_scheduled_backup(&fixture).await;
    let (actor, project, payload): (String, Option<String>, Value) = sqlx::query_as(
        "SELECT e.actor, e.project_id, e.payload::jsonb FROM checklist.events e
         JOIN checklist.backup_generations g ON g.id = e.payload->>'operation_id'
         WHERE e.kind = 'backup_created' AND g.state = 'complete' AND g.verified_at IS NOT NULL",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!((actor.as_str(), project), ("service:backup-schedule", None));
    assert_eq!(payload["origin"], "service");
    assert_eq!(payload["session_id"], "");
    assert_eq!(payload["project_ids"], json!([PROJECT]));
    assert_eq!(payload["operation_id"], json!(operation));
    assert_eq!(payload["reason"], "Scheduled verified backup");
}
