//! Tests for `external_item_get` (stored snapshot via `PgObjectSnapshotReader` managed-object
//! and PG inline-summary fallback, display-key resolution, `refresh: true` live fetch,
//! bounded truncation, paused-restore refusal, and zero note/ticket side effects).

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_integration_core::{
    FakeIssueSource, FakeItemRecord, IntegrationRefusalCode, NormalizedExternalState,
    ProjectedExternalState, ResolvedCredential,
};
use checklist_integration_intake::external_items::{ObjectPrefixReader, PgObjectSnapshotReader};
use checklist_integration_intake::{
    EXTERNAL_ITEM_GET_MAX_BYTES, ExternalItemGetRequest, IntakeError, IntakeFuture,
    IntegrationIntakeService, MemoryAttachmentStager, SnapshotReader,
};
use checklist_store_integrations::pause_all_links_after_restore;
use time::OffsetDateTime;
use uuid::Uuid;

use super::harness::{Cl755Fixture, PROJ, fake_config, github_item, github_manifest};

struct StubPrefixReader {
    expected_bucket: String,
    expected_key: String,
    payload: Vec<u8>,
}

impl ObjectPrefixReader for StubPrefixReader {
    fn read_prefix<'a>(
        &'a self,
        bucket: &'a str,
        object_key: &'a str,
        size: u64,
        limit: usize,
    ) -> IntakeFuture<'a, Result<Option<Vec<u8>>, IntakeError>> {
        let matched = bucket == self.expected_bucket
            && object_key == self.expected_key
            && size as usize == self.payload.len()
            && limit == EXTERNAL_ITEM_GET_MAX_BYTES;
        let bytes = matched.then(|| self.payload.clone());
        Box::pin(async move { Ok(bytes) })
    }
}

#[checklist_test_pg::integration_test]
async fn external_item_get_stored_and_refreshed_bounded_with_zero_side_effects() {
    let fx = Cl755Fixture::open().await;
    let now = OffsetDateTime::now_utc();
    let scope = "acme/widget";
    let secret = "tok-cl755-get";
    let item = github_item(scope, "42", "Widget crash", "Initial repro steps.", now);
    let env = fx.seed_github_env(scope, secret, item.clone()).await;
    let (task_id, ext_id) = env.import_item(&fx, &item).await;
    let task_key: String =
        sqlx::query_scalar("SELECT key FROM checklist.tickets WHERE project_id = $1 AND id = $2")
            .bind(PROJ)
            .bind(&task_id)
            .fetch_one(&fx.pool)
            .await
            .unwrap();

    let before = (
        fx.count("SELECT count(*) FROM checklist.tickets").await,
        fx.count("SELECT count(*) FROM checklist.messages").await,
    );
    verify_stored_read(&env.service, &env.stager, &task_key, &ext_id).await;
    let snap_att_id = verify_pg_inline_snapshot_reader(&fx, &env.service, &task_key, &ext_id).await;
    verify_managed_object_snapshot_reader(&fx, &env.service, (&task_id, &task_key, &snap_att_id))
        .await;
    verify_refreshed_and_paused(&fx, (scope, secret, &ext_id, now), env.creds, before).await;
    fx.teardown().await;
}

async fn verify_stored_read(
    svc: &IntegrationIntakeService,
    stager: &Arc<MemoryAttachmentStager>,
    task_key: &str,
    ext_id: &str,
) {
    // Pass display key (e.g. "EXT-10") to verify canonical key resolution on external_item_get.
    let stored = svc
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                task_id: Some(task_key.into()),
                refresh: false,
                ..Default::default()
            },
            Some(stager.as_ref() as &dyn SnapshotReader),
        )
        .await
        .unwrap();
    assert_eq!(stored.external_item_id, ext_id);
    assert!(!stored.refreshed && stored.live.is_none());
    assert!(
        stored
            .snapshot_excerpt
            .as_deref()
            .is_some_and(|s| s.contains("Widget crash"))
    );
    assert!(
        stored
            .attachments
            .iter()
            .any(|a| a.is_snapshot && a.filename == "external-snapshot.json")
    );
}

async fn verify_pg_inline_snapshot_reader(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    task_key: &str,
    ext_id: &str,
) -> String {
    // PG-only fallback (objects = None): hydrates from attachments.details["inline_snapshot_summary"].
    let pg_reader = PgObjectSnapshotReader::new(Arc::clone(&fx.primary), None);
    let inline = svc
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                task_id: Some(task_key.into()),
                refresh: false,
                ..Default::default()
            },
            Some(&pg_reader),
        )
        .await
        .unwrap();
    assert_eq!(inline.external_item_id, ext_id);
    assert!(
        inline
            .snapshot_excerpt
            .as_deref()
            .is_some_and(|s| s.contains("Initial repro steps."))
    );
    inline
        .snapshot_attachment_id
        .expect("snapshot attachment id")
}

async fn verify_managed_object_snapshot_reader(
    fx: &Cl755Fixture,
    svc: &IntegrationIntakeService,
    (task_id, task_key, snap_att_id): (&str, &str, &str),
) {
    // Managed object path (checklist.object_references JOIN checklist.objects -> ObjectPrefixReader).
    let obj_id = Uuid::new_v4();
    let series_id = Uuid::new_v4();
    let bucket = "checklist-managed";
    let key = format!(
        "projects/{PROJ}/tickets/{task_id}/attachment/{series_id}/v1/external-snapshot.json"
    );
    let payload = br#"{"schema_version":1,"title":"Object-backed Widget crash snapshot"}"#.to_vec();
    seed_snapshot_object(
        fx,
        (obj_id, series_id, task_id, snap_att_id),
        (bucket, &key, payload.len() as i64),
    )
    .await;
    let stub = Arc::new(StubPrefixReader {
        expected_bucket: bucket.into(),
        expected_key: key,
        payload,
    });
    let obj_reader = PgObjectSnapshotReader::new(Arc::clone(&fx.primary), Some(stub));
    let from_obj = svc
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                task_id: Some(task_key.into()),
                refresh: false,
                ..Default::default()
            },
            Some(&obj_reader),
        )
        .await
        .unwrap();
    assert!(
        from_obj
            .snapshot_excerpt
            .as_deref()
            .is_some_and(|s| s.contains("Object-backed Widget crash snapshot"))
    );
}

async fn seed_snapshot_object(
    fx: &Cl755Fixture,
    (obj_id, series_id, task_id, att_id): (Uuid, Uuid, &str, &str),
    (bucket, key, size): (&str, &str, i64),
) {
    let now = time::OffsetDateTime::now_utc();
    let digest = vec![0x11u8; 32];
    sqlx::query(
        "INSERT INTO checklist.objects (id, object_series_id, project_id, ticket_id, kind, \
         revision, object_version, bucket, bucket_role, object_key, display_name, size, sha256, \
         state, created_at, updated_at) VALUES ($1,$2,$3,$4,'attachment',1,1,$5,'managed',$6,\
         'external-snapshot.json',$7,$8,'available',$9,$9)",
    )
    .bind(obj_id)
    .bind(series_id)
    .bind(PROJ)
    .bind(task_id)
    .bind(bucket)
    .bind(key)
    .bind(size)
    .bind(digest)
    .bind(now)
    .execute(&fx.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references (
             object_id, ref_kind, ref_id, representation, project_id, ticket_id, active
         ) VALUES ($1, 'attachment', $2, 'original', $3, $4, true)",
    )
    .bind(obj_id)
    .bind(att_id)
    .bind(PROJ)
    .bind(task_id)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn verify_refreshed_and_paused(
    fx: &Cl755Fixture,
    (scope, secret, ext_id, now): (&str, &str, &str, OffsetDateTime),
    creds: BTreeMap<String, ResolvedCredential>,
    (tickets_before, messages_before): (i64, i64),
) {
    let svc2 = build_updated_service(fx, scope, secret, now, creds);
    verify_refreshed_read(
        fx,
        &svc2,
        (scope, ext_id),
        (tickets_before, messages_before),
    )
    .await;
    verify_paused_refusal(fx, &svc2, ext_id).await;
}

fn build_updated_service(
    fx: &Cl755Fixture,
    scope: &str,
    secret: &str,
    now: OffsetDateTime,
    creds: BTreeMap<String, ResolvedCredential>,
) -> IntegrationIntakeService {
    let mut updated = github_item(
        scope,
        "42",
        "Widget crash (updated)",
        &"X".repeat(EXTERNAL_ITEM_GET_MAX_BYTES + 4096),
        now,
    );
    updated.normalized_state = NormalizedExternalState::Closed;
    updated.state_label = "Closed".into();
    let source2 = Arc::new(FakeIssueSource::new(
        github_manifest(),
        fake_config(
            secret,
            scope,
            vec![FakeItemRecord {
                item: updated,
                is_pull_request: false,
                deleted_or_transferred: false,
            }],
        ),
    ));
    fx.build_service(vec![source2], creds).0
}

async fn verify_refreshed_read(
    fx: &Cl755Fixture,
    svc2: &IntegrationIntakeService,
    (scope, ext_id): (&str, &str),
    (tickets_before, messages_before): (i64, i64),
) {
    let refreshed = svc2
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                external_item_id: Some(ext_id.into()),
                refresh: true,
                correlation_id: "cl755-refresh".into(),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(refreshed.refreshed && refreshed.truncated);
    assert_eq!(refreshed.normalized_state, ProjectedExternalState::Closed);
    let live = refreshed.live.expect("live view returned on refresh=true");
    assert_eq!(live.title, "Widget crash (updated)");
    assert!(live.body_markdown.len() <= 24 * 1024);

    let by_coords = svc2
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                provider_id: Some("github".into()),
                host: Some("github.com".into()),
                external_scope: Some(scope.into()),
                external_id: Some("42".into()),
                refresh: false,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_coords.external_item_id, ext_id);
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.tickets").await,
        tickets_before
    );
    assert_eq!(
        fx.count("SELECT count(*) FROM checklist.messages").await,
        messages_before
    );
}

async fn verify_paused_refusal(fx: &Cl755Fixture, svc2: &IntegrationIntakeService, ext_id: &str) {
    let mut conn = fx.pool.acquire().await.unwrap();
    pause_all_links_after_restore(&mut conn).await.unwrap();
    drop(conn);
    let paused_err = svc2
        .external_item_get_with_snapshot(
            &ExternalItemGetRequest {
                project_id: PROJ.into(),
                external_item_id: Some(ext_id.into()),
                refresh: true,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        paused_err.refusal_code(),
        Some(IntegrationRefusalCode::IntegrationLinkPausedRestore)
    );
}
