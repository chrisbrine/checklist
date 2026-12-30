//! CL-997 regression tests for managed S3 attachment persistence, unified snapshot
//! read-after-write, and upload-before-PG-commit ordering.

use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use checklist_integration_activity::{
    PgDetailsSnapshotStore, SNAPSHOT_FILENAME, SnapshotAttachmentStore, SnapshotWriteRequest,
};
use checklist_integration_core::{
    ExternalAttachmentRef, FakeAttachmentBehavior, FakeIssueSource, FakeSourceConfig,
    IntegrationProviderRegistry, NormalizedExternalState,
};
use checklist_integration_runner::{
    ManagedObjectBackend, ObjectBackendFuture, build_managed_stores, configure_runtime_hooks,
};
use ring::digest;
use time::OffsetDateTime;

use crate::support::{
    TestHarness,
    sources::{TEST_HOST, mock_item, mock_manifest, mock_scope, valid_token_behavior},
};

struct FakeObjectBackend {
    bucket: String,
    objects: Mutex<BTreeMap<(String, String), Vec<u8>>>,
    fail_puts: AtomicBool,
}

impl FakeObjectBackend {
    fn new() -> Self {
        Self {
            bucket: "checklist-managed".into(),
            objects: Mutex::new(BTreeMap::new()),
            fail_puts: AtomicBool::new(false),
        }
    }

    fn set_fail_puts(&self, fail: bool) {
        self.fail_puts.store(fail, Ordering::Release);
    }

    fn get(&self, bucket: &str, key: &str) -> Option<Vec<u8>> {
        self.objects
            .lock()
            .unwrap()
            .get(&(bucket.to_owned(), key.to_owned()))
            .cloned()
    }

    fn object_count(&self) -> usize {
        self.objects.lock().unwrap().len()
    }

    fn put_sync(
        &self,
        bucket: &str,
        key: &str,
        sha256: [u8; 32],
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        if self.fail_puts.load(Ordering::Acquire) {
            return Err("injected S3 put failure".into());
        }
        if digest::digest(&digest::SHA256, &bytes).as_ref() != sha256 {
            return Err("sha256 mismatch".into());
        }
        let mut map = self.objects.lock().unwrap();
        let entry_key = (bucket.to_owned(), key.to_owned());
        match map.get(&entry_key) {
            Some(existing) if existing.as_slice() == bytes.as_slice() => Ok(()),
            Some(_) => {
                Err("immutable managed object key already exists with different bytes".into())
            }
            None => {
                map.insert(entry_key, bytes);
                Ok(())
            }
        }
    }

    fn read_sync(
        &self,
        bucket: &str,
        key: &str,
        size: u64,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let Some(bytes) = self.get(bucket, key) else {
            return Ok(None);
        };
        if bytes.len() as u64 != size {
            return Err(format!("size mismatch: {size} vs {}", bytes.len()));
        }
        Ok(Some(bytes.into_iter().take(limit).collect()))
    }
}

impl ManagedObjectBackend for FakeObjectBackend {
    fn managed_bucket(&self) -> &str {
        &self.bucket
    }

    fn put_managed_final<'a>(
        &'a self,
        bucket: &'a str,
        key: &'a str,
        sha256: [u8; 32],
        bytes: Vec<u8>,
    ) -> ObjectBackendFuture<'a, Result<(), String>> {
        let res = self.put_sync(bucket, key, sha256, bytes);
        Box::pin(async move { res })
    }

    fn read_managed_bytes<'a>(
        &'a self,
        bucket: &'a str,
        key: &'a str,
        size: u64,
        limit: usize,
    ) -> ObjectBackendFuture<'a, Result<Option<Vec<u8>>, String>> {
        let res = self.read_sync(bucket, key, size, limit);
        Box::pin(async move { res })
    }
}

fn registry_with_attachment(
    t0: OffsetDateTime,
    payload: Vec<u8>,
) -> Arc<IntegrationProviderRegistry> {
    let mut manifest = mock_manifest();
    manifest.capabilities.attachments = true;
    let url = format!("https://{TEST_HOST}/files/crash.png");
    let mut rec = mock_item("acme/att-repo", "42", NormalizedExternalState::Open, t0);
    rec.item.attachments.push(ExternalAttachmentRef {
        external_attachment_id: Some("att-42".into()),
        filename: "crash.png".into(),
        media_type: Some("image/png".into()),
        declared_bytes: Some(payload.len() as u64),
        download_url: url.clone(),
        requires_provider_auth: true,
        skip_reason: None,
    });
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_s3".into(), valid_token_behavior("s3-bot"));
    cfg.scopes.push(mock_scope("acme/att-repo"));
    cfg.items.insert("acme/att-repo".into(), vec![rec]);
    cfg.attachments
        .insert(url, FakeAttachmentBehavior::Bytes { data: payload });
    let src = Arc::new(FakeIssueSource::new(manifest, cfg));
    Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(src)
            .unwrap()
            .build(),
    )
}

#[checklist_test_pg::integration_test]
async fn managed_stager_persists_attachments_and_snapshot_read_after_write_and_ordering() {
    let png_bytes = b"REAL-PNG-BINARY-PAYLOAD-CL997".to_vec();
    let registry = registry_with_attachment(OffsetDateTime::now_utc(), png_bytes.clone());
    let fx = TestHarness::start(Arc::clone(&registry)).await;
    let backend = Arc::new(FakeObjectBackend::new());
    let backend_dyn: Arc<dyn ManagedObjectBackend> = backend.clone();
    let (stager, snapshots) = build_managed_stores(Arc::clone(&fx.primary), backend_dyn);
    verify_multibyte_filename_key_bounds(stager.as_ref()).await;
    configure_runtime_hooks(
        fx.identity,
        Arc::new(AtomicBool::new(false)),
        Some(stager),
        Some(Arc::clone(&snapshots)),
    );
    let conn = fx.create_encrypted_connection("tok_s3", "s3-bot").await;
    fx.create_link(&conn, "proj-alpha", "acme/att-repo", 25)
        .await;
    let runtime = super::cl997_regressions::build_runtime(&fx, registry);
    assert_eq!(fx.run_global_check(&runtime).await.0, 1);

    let (task_id, item_id, snap_id) = load_imported_ticket(&fx).await;
    verify_downloaded_attachment_persisted(&fx, &backend, &task_id, &png_bytes).await;
    verify_snapshot_failure_leaves_pg_clean(
        &fx,
        &backend,
        snapshots.as_ref(),
        (&task_id, &item_id, &snap_id),
    )
    .await;
    verify_pg_failure_after_s3_put_does_not_brick_refresh(
        &fx,
        &backend,
        snapshots.as_ref(),
        (&task_id, &item_id, &snap_id),
    )
    .await;
    verify_snapshot_read_after_write(
        &fx,
        &backend,
        snapshots.as_ref(),
        (&task_id, &item_id, &snap_id),
    )
    .await;
    fx.teardown().await;
}

async fn load_imported_ticket(fx: &TestHarness) -> (String, String, String) {
    sqlx::query_as(
        "SELECT task_id::text, id::text, snapshot_attachment_id::text
         FROM checklist.external_items WHERE project_id = 'proj-alpha' LIMIT 1",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap()
}

async fn verify_downloaded_attachment_persisted(
    fx: &TestHarness,
    backend: &FakeObjectBackend,
    task_id: &str,
    expected_bytes: &[u8],
) {
    let row: (String, String, String, i64, String) = sqlx::query_as(
        "SELECT a.id::text, o.bucket, o.object_key, o.size::bigint, o.state
         FROM checklist.attachments a
         JOIN checklist.object_references r
           ON r.project_id = a.project_id AND r.ref_kind = 'attachment'
          AND r.ref_id = a.id AND r.active = true AND r.representation = 'original'
         JOIN checklist.objects o ON o.id = r.object_id
         WHERE a.project_id = 'proj-alpha' AND a.task_id = $1 AND a.name = 'crash.png'",
    )
    .bind(task_id)
    .fetch_one(&fx.pool)
    .await
    .expect("downloaded attachment must have active backing objects row");
    assert_eq!(
        (row.3 as usize, row.4.as_str()),
        (expected_bytes.len(), "available")
    );
    assert_eq!(backend.get(&row.1, &row.2).as_deref(), Some(expected_bytes));
}

async fn verify_snapshot_failure_leaves_pg_clean(
    fx: &TestHarness,
    backend: &FakeObjectBackend,
    snapshots: &dyn SnapshotAttachmentStore,
    ids: (&str, &str, &str),
) {
    let (task_id, item_id, snap_id) = ids;
    backend.set_fail_puts(true);
    let failed_bytes = br#"{"schema_version":1,"labels":["should-not-commit"]}"#.to_vec();
    let req = snapshot_write_req(task_id, item_id, snap_id, failed_bytes);
    assert!(snapshots.save_snapshot(req).await.is_err());
    let rev: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.attachments WHERE project_id = 'proj-alpha' AND id = $1",
    )
    .bind(snap_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(rev, 1, "PG row must stay untouched when S3 put fails");
}

async fn verify_pg_failure_after_s3_put_does_not_brick_refresh(
    fx: &TestHarness,
    backend: &FakeObjectBackend,
    snapshots: &dyn SnapshotAttachmentStore,
    ids: (&str, &str, &str),
) {
    let (task_id, item_id, snap_id) = ids;
    backend.set_fail_puts(false);
    let objects_before = backend.object_count();
    install_fail_objects_trigger(fx).await;

    let orphan_bytes = br#"{"schema_version":1,"observed_at":"2026-12-28T00:00:01Z"}"#.to_vec();
    let res = snapshots
        .save_snapshot(snapshot_write_req(task_id, item_id, snap_id, orphan_bytes))
        .await;
    drop_fail_objects_trigger(fx).await;
    assert!(res.is_err(), "injected PG failure must fail save_snapshot");
    assert_eq!(
        backend.object_count(),
        objects_before + 1,
        "S3 PUT must have committed an orphaned object before PG rolled back"
    );

    let retry_bytes = br#"{"schema_version":1,"observed_at":"2026-12-28T00:00:02Z"}"#.to_vec();
    save_and_verify_snapshot(snapshots, ids, retry_bytes).await;
    assert_eq!(backend.object_count(), objects_before + 2);
}

async fn save_and_verify_snapshot(
    snapshots: &dyn SnapshotAttachmentStore,
    ids: (&str, &str, &str),
    bytes: Vec<u8>,
) {
    let (task_id, item_id, snap_id) = ids;
    let stored = snapshots
        .save_snapshot(snapshot_write_req(task_id, item_id, snap_id, bytes.clone()))
        .await
        .expect("snapshot save succeeds");
    assert_eq!(stored.attachment_id, snap_id);
    let loaded = snapshots
        .load_snapshot("proj-alpha", task_id, &stored.attachment_id)
        .await
        .expect("read after write succeeds")
        .expect("snapshot bytes present");
    assert_eq!(loaded, bytes);
}

async fn verify_multibyte_filename_key_bounds(
    stager: &dyn checklist_integration_intake::AttachmentStager,
) {
    let cjk = "漢".repeat(100);
    let emoji = "😀".repeat(100);
    for name in [
        cjk.as_str(),
        emoji.as_str(),
        "../bad%name\\file\x07.png",
        "..",
    ] {
        let staged = stager
            .stage_downloaded_bytes("proj-alpha", "att-mb", name, "text/plain", b"hi".to_vec())
            .await
            .expect("multibyte filename stages cleanly");
        let obj = staged.object_ref.expect("object_ref populated");
        let parts: Vec<&str> = obj.object_key.split('/').collect();
        assert_eq!(parts.len(), 7);
        assert!(parts[6].starts_with(&format!("{}-", obj.object_id)));
        assert!(parts.iter().all(|p| (1..=255).contains(&p.len())));
        assert!(
            parts
                .iter()
                .all(|p| !p.contains(['%', '\\']) && !p.chars().any(char::is_control))
        );
        let escaped: usize = obj
            .object_key
            .bytes()
            .map(|b| 3 - 2 * usize::from(b.is_ascii_alphanumeric() || b"/-_.~".contains(&b)))
            .sum();
        assert!(escaped <= 1024);
    }
}

async fn install_fail_objects_trigger(fx: &TestHarness) {
    sqlx::query(
        "CREATE OR REPLACE FUNCTION checklist.cl997_fail_object_insert()
         RETURNS trigger AS $$
         BEGIN
             RAISE EXCEPTION 'injected PG commit failure after S3 PUT';
         END;
         $$ LANGUAGE plpgsql",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER cl997_fail_objects_trig
         BEFORE INSERT ON checklist.objects
         FOR EACH ROW EXECUTE FUNCTION checklist.cl997_fail_object_insert()",
    )
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn drop_fail_objects_trigger(fx: &TestHarness) {
    sqlx::query("DROP TRIGGER IF EXISTS cl997_fail_objects_trig ON checklist.objects")
        .execute(&fx.pool)
        .await
        .unwrap();
    sqlx::query("DROP FUNCTION IF EXISTS checklist.cl997_fail_object_insert()")
        .execute(&fx.pool)
        .await
        .unwrap();
}

async fn verify_snapshot_read_after_write(
    fx: &TestHarness,
    backend: &FakeObjectBackend,
    snapshots: &dyn SnapshotAttachmentStore,
    ids: (&str, &str, &str),
) {
    let (_, _, snap_id) = ids;
    backend.set_fail_puts(false);
    let v2 =
        br#"{"schema_version":1,"labels":["bug","verified-v2"],"comment_ids":["c-9"]}"#.to_vec();
    save_and_verify_snapshot(snapshots, ids, v2).await;
    let pg = PgDetailsSnapshotStore::new(Arc::clone(&fx.primary));
    assert!(
        pg.load_object_locator("proj-alpha", "wrong-task-id", snap_id)
            .await
            .unwrap()
            .is_none(),
        "load_object_locator must enforce ticket_id scope"
    );
}

fn snapshot_write_req(
    task_id: &str,
    item_id: &str,
    snap_id: &str,
    bytes: Vec<u8>,
) -> SnapshotWriteRequest {
    let sha256: [u8; 32] = digest::digest(&digest::SHA256, &bytes)
        .as_ref()
        .try_into()
        .expect("sha256 length");
    SnapshotWriteRequest {
        project_id: "proj-alpha".into(),
        task_id: task_id.into(),
        provider_id: "mockhub".into(),
        external_item_id: item_id.into(),
        external_key: "acme/att-repo#42".into(),
        filename: SNAPSHOT_FILENAME.into(),
        sha256,
        bytes,
        existing_attachment_id: Some(snap_id.into()),
    }
}
