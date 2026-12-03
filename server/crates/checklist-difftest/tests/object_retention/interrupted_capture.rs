use super::*;

pub(crate) async fn restart_capture(interruption: &str) {
    let g = Gear::new().await;
    ticket(&g.f.pool, "capture-restart", 300).await;
    g.object("capture-restart", b"frozen managed bytes").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (operation, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(operation).await.unwrap();
    let db = g.scratch.join(format!("database-{operation}"));
    let manifest = g.scratch.join(format!("manifest-{operation}"));
    if interruption == "dump" {
        assert_interrupted_dump(&g, operation, &db, &manifest).await;
    } else if interruption == "manifest" {
        tokio::fs::write(&manifest, b"{\"format\":").await.unwrap();
    } else {
        replay_dispatched_capture(&g, operation, &lease, &run, &db, &manifest).await;
        return;
    }
    assert_eq!(
        backup_finish(&g, operation, &lease, &run, 1).await.len(),
        64
    );
}

async fn assert_interrupted_dump(
    g: &Gear,
    operation: Uuid,
    db: &std::path::Path,
    manifest: &std::path::Path,
) {
    assert!(matches!(
        g.capture
            .materialize(
                operation,
                CaptureFiles {
                    database: db,
                    manifest,
                },
                &InterruptedDump,
            )
            .await,
        Err(Error::Unproved)
    ));
    assert!(!db.exists(), "a stopped dump occupied the completed path");
    let prefix = assert_encrypted_partial_dump(g, operation).await;
    CaptureFiles {
        database: db,
        manifest,
    }
    .retire()
    .await
    .unwrap();
    let mut scratch = tokio::fs::read_dir(&g.scratch).await.unwrap();
    while let Some(entry) = scratch.next_entry().await.unwrap() {
        assert!(!entry.file_name().to_string_lossy().starts_with(&prefix));
    }
    assert!(
        tokio::fs::read_dir(&g.backup_root)
            .await
            .unwrap()
            .next_entry()
            .await
            .unwrap()
            .is_none()
    );
}

async fn replay_dispatched_capture(
    g: &Gear,
    operation: Uuid,
    lease: &Lease,
    run: &OperationRun,
    db: &std::path::Path,
    manifest: &std::path::Path,
) {
    let writer = SnapshotFixture {
        primary: g.f.pool.clone(),
        expected: 1,
    };
    g.capture
        .materialize(
            operation,
            CaptureFiles {
                database: db,
                manifest,
            },
            &writer,
        )
        .await
        .unwrap();
    let (database_part, database_key, manifest_part, manifest_key, managed_key):
            (Uuid, String, Uuid, String, String) = sqlx::query_as(
                "SELECT d.id,d.object_key,m.id,m.object_key,p.locator
                 FROM checklist.backup_capture_barriers b JOIN checklist.objects d ON d.id=b.database_part
                 JOIN checklist.objects m ON m.id=b.manifest_part
                 JOIN checklist.backup_objects p ON p.backup_id=b.backup_id
                 WHERE b.backup_id=$1 AND b.database_dispatch_at IS NOT NULL
                   AND b.manifest_dispatch_at IS NOT NULL",
            ).bind(operation.to_string()).fetch_one(&g.f.pool).await.unwrap();
    // Recreate the commit/rename gap and a dispatch without an S3 effect.
    tokio::fs::rename(
        &db,
        g.scratch
            .join(format!("database-{operation}.partial-{database_part}")),
    )
    .await
    .unwrap();
    for key in [&database_key, &manifest_key, &managed_key] {
        g.recovery
            .remove(&g.recovery.locator(key).unwrap())
            .await
            .unwrap();
    }
    sqlx::query("UPDATE checklist.objects SET state='verifying' WHERE id IN ($1,$2)")
        .bind(database_part)
        .bind(manifest_part)
        .execute(&g.f.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM checklist.backup_objects WHERE backup_id=$1")
        .bind(operation.to_string())
        .execute(&g.f.pool)
        .await
        .unwrap();
    assert_capture_replayed(
        g,
        operation,
        lease,
        run,
        db,
        (&database_key, &manifest_key, &managed_key, manifest_part),
    )
    .await;
}

async fn assert_encrypted_partial_dump(g: &Gear, operation: Uuid) -> String {
    let prefix = format!("database-{operation}.partial-");
    let mut scratch = tokio::fs::read_dir(&g.scratch).await.unwrap();
    let mut found = false;
    while let Some(entry) = scratch.next_entry().await.unwrap() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            found = true;
            let partial = tokio::fs::read(entry.path()).await.unwrap();
            assert!(partial.starts_with(b"age-encryption.org/v1\n"));
            assert!(!partial.windows(5).any(|part| part == b"PGDMP"));
        }
    }
    assert!(found, "the aborted dump wrote an encrypted header");
    prefix
}

async fn assert_capture_replayed(
    g: &Gear,
    operation: Uuid,
    lease: &Lease,
    run: &OperationRun,
    db: &std::path::Path,
    expected: (&str, &str, &str, Uuid),
) {
    let (database_key, manifest_key, managed_key, manifest_part) = expected;
    let digest = backup_finish(g, operation, lease, run, 1).await;
    assert_eq!(digest.len(), 64);
    assert!(!db.exists());
    for key in [&database_key, &manifest_key, &managed_key] {
        assert!(
            !g.recovery
                .absent(&g.recovery.locator(key).unwrap())
                .await
                .unwrap()
        );
    }
    let resumed_manifest: Uuid =
        sqlx::query_scalar("SELECT manifest_object FROM checklist.backup_generations WHERE id=$1")
            .bind(operation.to_string())
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    assert_eq!(resumed_manifest, manifest_part);
}
